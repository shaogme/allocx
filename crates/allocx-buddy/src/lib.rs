//! Bounded multi-root buddy allocation with indexed free blocks.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{
    alloc::Layout,
    cell::RefCell,
    error::Error,
    fmt::{self, Debug, Display, Formatter},
    mem::{align_of, size_of},
    ptr::NonNull,
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
    MemoryStatsParts, Release, Trim, TrimError, TrimReport,
};
use allocx_index::Radix;
use allocx_source::{Extent, ExtentSource, ReclaimFree, SourceError, SourceOutcome};

#[derive(Clone, Copy)]
struct FreeNode {
    next: Option<NonNull<FreeNode>>,
    prev: Option<NonNull<FreeNode>>,
}

/// The root and minimum block sizes for a Buddy allocator.
///
/// The minimum block must fit and align two intrusive free-list links. Both orders must produce
/// valid layouts, and min_order cannot exceed root_order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BuddyOptions {
    /// The root extent size is 2 to the power of root_order bytes.
    pub root_order: u32,
    /// The smallest managed block size is 2 to the power of min_order bytes.
    pub min_order: u32,
}

/// A construction error that returns the original extent source.
pub struct BuddyInitError<S> {
    source: S,
    error: AllocError,
}

impl<S> BuddyInitError<S> {
    /// Returns the fixed-size reason construction failed.
    pub const fn alloc_error(&self) -> AllocError {
        self.error
    }

    /// Returns the source so the caller can retry or choose another strategy.
    pub fn into_source(self) -> S {
        self.source
    }
}

impl<S> Display for BuddyInitError<S> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.error, formatter)
    }
}

impl<S> Debug for BuddyInitError<S> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BuddyInitError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl<S> Error for BuddyInitError<S> {}

struct State<const N: usize, const BYTES: usize> {
    index: Radix<N>,
    roots: [Option<Extent>; N],
    live: [usize; N],
    maps: [[u8; BYTES]; N],
    lists: [Option<NonNull<FreeNode>>; usize::BITS as usize],
    nonempty: usize,
    blocks: usize,
    retained: usize,
    #[cfg(feature = "diagnostics")]
    checks: usize,
}

impl<const N: usize, const BYTES: usize> State<N, BYTES> {
    fn empty() -> Self {
        Self {
            index: Radix::empty(),
            roots: [const { None }; N],
            live: [0; N],
            maps: [[0; BYTES]; N],
            lists: [None; usize::BITS as usize],
            nonempty: 0,
            blocks: 0,
            retained: 0,
            #[cfg(feature = "diagnostics")]
            checks: 0,
        }
    }

    // A breadth-first bit denotes exactly one linked block, never a split
    // ancestor or a child hidden under a free ancestor.
    fn bit(max: u32, order: u32, offset: usize) -> (usize, u8) {
        let bit = ((1usize << (max - order)) - 1) + (offset >> order);
        (bit / 8, 1 << (bit % 8))
    }

    fn push(&mut self, root: usize, max: u32, order: u32, pointer: NonNull<u8>) {
        let node = pointer.cast::<FreeNode>();
        let offset = pointer.addr().get() & ((1usize << max) - 1);
        let (byte, mask) = Self::bit(max, order, offset);
        let head = &mut self.lists[order as usize];
        // SAFETY: The block has just become exclusively free, is large and
        // aligned enough for both links, and the old head is still free (C3,C7).
        unsafe {
            node.as_ptr().write(FreeNode {
                next: *head,
                prev: None,
            });
            if let Some(old) = *head {
                (*old.as_ptr()).prev = Some(node);
            }
        }
        *head = Some(node);
        self.nonempty |= 1 << order;
        self.maps[root][byte] |= mask;
    }

    fn unlink(&mut self, root: usize, max: u32, order: u32, pointer: NonNull<u8>) {
        let offset = pointer.addr().get() & ((1usize << max) - 1);
        let (byte, mask) = Self::bit(max, order, offset);
        let head = &mut self.lists[order as usize];
        // SAFETY: Called only for a linked head or after testing its exact
        // membership bit. No links live in an allocated block (C3,C7,C11).
        unsafe {
            let links = pointer.cast::<FreeNode>().as_ptr().read();
            if let Some(prev) = links.prev {
                (*prev.as_ptr()).next = links.next;
            } else {
                *head = links.next;
            }
            if let Some(next) = links.next {
                (*next.as_ptr()).prev = links.prev;
            }
        }
        self.maps[root][byte] &= !mask;
        if head.is_none() {
            self.nonempty &= !(1 << order);
        }
    }

    fn publish(&mut self, extent: Extent, order: u32) -> Result<(), Extent> {
        let base = extent.base();
        let size = 1usize << order;
        if extent.len() < size || !base.addr().get().is_multiple_of(size) {
            return Err(extent);
        }
        let Some(retained) = self.retained.checked_add(extent.len()) else {
            return Err(extent);
        };
        let Some(i) = self.index.insert(base.addr().get() >> order) else {
            return Err(extent);
        };
        self.roots[i] = Some(extent);
        self.retained = retained;
        self.push(i, order, order, base);
        Ok(())
    }

    fn allocate(&mut self, target: u32, max: u32) -> Result<Option<NonNull<u8>>, AllocError> {
        let choices = self.nonempty & (usize::MAX << target);
        if choices == 0 {
            return Ok(None);
        }
        let mut order = choices.trailing_zeros();
        let block = self.lists[order as usize]
            .ok_or(AllocError::corrupt_state())?
            .cast::<u8>();
        let i = self
            .index
            .find(block.addr().get() >> max)
            .ok_or(AllocError::corrupt_state())?;
        let live = self
            .blocks
            .checked_add(1)
            .ok_or(AllocError::metadata_exhausted())?;
        self.unlink(i, max, order, block);
        while order > target {
            order -= 1;
            // SAFETY: Each right half lies within this free block of the
            // preceding order; block was derived from the stable root (C11).
            let right = unsafe { block.add(1 << order) };
            self.push(i, max, order, right);
        }
        self.blocks = live;
        self.live[i] += 1;
        Ok(Some(block))
    }

    fn release(&mut self, address: usize, mut order: u32, max: u32) {
        let Some(i) = self.index.find(address >> max) else {
            return;
        };
        let Some(extent) = self.roots[i].as_ref() else {
            return;
        };
        let base = extent.base();
        let mut offset = address - base.addr().get();
        if self.live[i] == 0 || !offset.is_multiple_of(1 << order) {
            return;
        }
        while order < max {
            let buddy = offset ^ (1 << order);
            let (byte, mask) = Self::bit(max, order, buddy);
            #[cfg(feature = "diagnostics")]
            {
                self.checks = self.checks.saturating_add(1);
            }
            if self.maps[i][byte] & mask == 0 {
                break;
            }
            // SAFETY: XOR changes only an in-root bit. Membership proves this
            // exact order is free, so reading the two links is valid (C7,C11).
            let other = unsafe { base.add(buddy) };
            self.unlink(i, max, order, other);
            offset = offset.min(buddy);
            order += 1;
        }
        // SAFETY: Each coalescing step retained the lower in-root offset.
        self.push(i, max, order, unsafe { base.add(offset) });
        self.live[i] -= 1;
        self.blocks -= 1;
    }

    fn take_empty(&mut self, max: u32) -> Result<Option<Extent>, AllocError> {
        let Some(head) = self.lists[max as usize] else {
            return Ok(None);
        };
        let key = head.addr().get() >> max;
        let i = self.index.find(key).ok_or(AllocError::corrupt_state())?;
        let extent = self.roots[i].as_ref().ok_or(AllocError::corrupt_state())?;
        if self.live[i] != 0 || self.maps[i][0] & 1 == 0 || extent.base() != head.cast() {
            return Err(AllocError::corrupt_state());
        }
        self.retained -= extent.len();
        self.unlink(i, max, max, head.cast());
        self.index.remove(key);
        Ok(self.roots[i].take())
    }
}

/// A movable, single-threaded buddy engine. N bounds simultaneously leased
/// roots; BYTES reserves the membership bitmap for each root inline.
pub struct Buddy<S: ExtentSource, const N: usize = 1, const BYTES: usize = 1024> {
    source: RefCell<Option<S>>,
    state: RefCell<State<N, BYTES>>,
    request: AllocRequest,
    max: u32,
    min: u32,
}

impl<S: ExtentSource> Buddy<S> {
    /// Creates a single-root engine with space for up to 4096 minimum blocks.
    pub fn try_new_in(source: S, options: BuddyOptions) -> Result<Self, BuddyInitError<S>> {
        Self::try_growing_in(source, options)
    }
}

impl<S: ExtentSource, const N: usize, const BYTES: usize> Buddy<S, N, BYTES> {
    /// Acquires the first root now and grows on demand up to N. The bitmap
    /// requires ceil((2 * leaves - 1)/8) bytes per root.
    pub fn try_growing_in(mut source: S, options: BuddyOptions) -> Result<Self, BuddyInitError<S>> {
        let request = match Self::validate(options) {
            Ok(r) => r,
            Err(error) => return Err(BuddyInitError { source, error }),
        };
        let extent = match source.try_acquire(request) {
            Ok(e) => e,
            Err(error) => {
                return Err(BuddyInitError {
                    source,
                    error: error.alloc_error(),
                });
            }
        };
        let mut state = State::empty();
        if let Err(extent) = state.publish(extent, options.root_order) {
            // SAFETY: Publication failed before deriving any block (C4,C6).
            unsafe { source.release_extent(extent) };
            return Err(BuddyInitError {
                source,
                error: AllocError::corrupt_state(),
            });
        }
        Ok(Self {
            source: RefCell::new(Some(source)),
            state: RefCell::new(state),
            request,
            max: options.root_order,
            min: options.min_order,
        })
    }

    fn validate(options: BuddyOptions) -> Result<AllocRequest, AllocError> {
        let root = 1usize
            .checked_shl(options.root_order)
            .ok_or(AllocError::unsupported_layout())?;
        let min = 1usize
            .checked_shl(options.min_order)
            .ok_or(AllocError::unsupported_layout())?;
        if min > root || min < size_of::<FreeNode>() || min < align_of::<FreeNode>() {
            return Err(AllocError::unsupported_layout());
        }
        let layout =
            Layout::from_size_align(root, root).map_err(|_| AllocError::unsupported_layout())?;
        if N == 0 || BYTES < (2 * (root / min) - 1).div_ceil(8) {
            return Err(AllocError::metadata_exhausted());
        }
        AllocRequest::try_new(layout).map_err(|_| AllocError::unsupported_layout())
    }

    fn order(&self, request: AllocRequest) -> Result<u32, AllocError> {
        let layout = request.layout();
        let size = layout.size().max(layout.align()).max(1 << self.min);
        if size > self.request.layout().size() {
            return Err(AllocError::unsupported_layout());
        }
        Ok(size.next_power_of_two().trailing_zeros())
    }

    /// Returns the inline metadata layout, excluding the source handle.
    pub const fn metadata_layout() -> Layout {
        Layout::new::<State<N, BYTES>>()
    }

    /// Number of currently leased roots.
    pub fn root_count(&self) -> usize {
        self.state.borrow().index.count()
    }

    /// Managed bytes, excluding any excess tail retained in the source lease.
    pub fn capacity(&self) -> usize {
        self.root_count() << self.max
    }

    /// Returns the current number of live blocks.
    pub fn live_blocks(&self) -> usize {
        self.state.borrow().blocks
    }

    /// Number of exact same-order buddy membership tests since initialization.
    #[cfg(feature = "diagnostics")]
    pub fn membership_checks(&self) -> usize {
        self.state.borrow().checks
    }

    /// Decommits only source-owned free pages, separately from returning roots.
    pub fn try_reclaim_free(&mut self, target: usize) -> Result<S::Report, S::Error>
    where
        S: ReclaimFree,
    {
        self.source
            .get_mut()
            .as_mut()
            .expect("source is present until consumption")
            .try_reclaim_free(target)
    }

    /// Returns the original source after returning all roots, or this engine
    /// unchanged if any live blocks remain.
    pub fn try_into_source(mut self) -> SourceOutcome<S, Self> {
        if self.live_blocks() == 0
            && self.try_trim(usize::MAX).is_ok()
            && let Some(source) = self.source.get_mut().take()
        {
            return SourceOutcome::Released(source);
        }
        SourceOutcome::Busy(self)
    }
}

impl<S: ExtentSource, const N: usize, const BYTES: usize> Drop for Buddy<S, N, BYTES> {
    fn drop(&mut self) {
        let _ = self.try_trim(usize::MAX);
    }
}

// SAFETY: Only stable source blocks are linked. Moving the engine moves the
// unique source and inline slot numbers, never the leased storage (C10–C11).
unsafe impl<S: ExtentSource + Send, const N: usize, const BYTES: usize> Send
    for Buddy<S, N, BYTES>
{
}

// SAFETY: Checked size classes and exact free membership keep returned blocks
// aligned and disjoint. No engine borrow crosses an acquisition callback (C1–C4).
unsafe impl<S: ExtentSource, const N: usize, const BYTES: usize> Allocate for Buddy<S, N, BYTES> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let target = self.order(request)?;
        let mut source = self
            .source
            .try_borrow_mut()
            .map_err(|_| AllocError::would_block())?;
        if let Some(block) = self.state.borrow_mut().allocate(target, self.max)? {
            return Ok(block);
        }
        if self.root_count() == N {
            return Err(AllocError::exhausted());
        }
        let source = source.as_mut().ok_or(AllocError::corrupt_state())?;
        let extent = source
            .try_acquire(self.request)
            .map_err(SourceError::alloc_error)?;
        let mut state = self.state.borrow_mut();
        if state.nonempty & (usize::MAX << target) != 0 {
            drop(state);
            // SAFETY: Reentrant release made an old root usable. This new
            // lease has never been published or subdivided.
            unsafe { source.release_extent(extent) };
        } else if let Err(extent) = state.publish(extent, self.max) {
            drop(state);
            // SAFETY: No derived owner exists after rejected publication.
            unsafe { source.release_extent(extent) };
            return Err(AllocError::corrupt_state());
        } else {
            drop(state);
        }
        self.state
            .borrow_mut()
            .allocate(target, self.max)?
            .ok_or(AllocError::corrupt_state())
    }
}

// SAFETY: C5 gives the exact order and same live domain. Membership bits guard
// all intrusive reads and no source operation is needed to merge (C6,C7,C11).
unsafe impl<S: ExtentSource, const N: usize, const BYTES: usize> Release for Buddy<S, N, BYTES> {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        if let Ok(order) = self.order(request) {
            self.state
                .borrow_mut()
                .release(pointer.addr().get(), order, self.max);
        }
    }
}

// SAFETY: Only unlinked order-M roots with no live owners are returned (C9).
unsafe impl<S: ExtentSource, const N: usize, const BYTES: usize> Trim for Buddy<S, N, BYTES> {
    fn try_trim(&mut self, target: usize) -> Result<TrimReport, TrimError> {
        let mut report = TrimReport::default();
        while report.bytes_released() < target {
            let Some(source) = self.source.get_mut().as_mut() else {
                break;
            };
            let Some(extent) = self
                .state
                .get_mut()
                .take_empty(self.max)
                .map_err(|e| TrimError::new(report, e))?
            else {
                break;
            };
            // Counts are bounded by retained bytes checked at every publication.
            report = TrimReport::new(
                report.bytes_released() + extent.len(),
                report.blocks_released() + 1,
            );
            // SAFETY: The unique whole lease was detached before this call.
            unsafe { source.release_extent(extent) };
        }
        Ok(report)
    }
}

impl<S: ExtentSource, const N: usize, const BYTES: usize> Inspect for Buddy<S, N, BYTES> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let state = self.state.borrow();
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_blocks: Some(state.blocks),
            retained_bytes: Some(state.retained),
            ..MemoryStatsParts::default()
        });
        output.push_node("allocx-buddy::Buddy", None, parent, stats);
    }
}

#[cfg(test)]
#[test]
fn each_model_step_agrees_with_free_bits_and_both_link_directions() {
    use core::mem::MaybeUninit;

    use allocx_buffer::BufferSource;

    #[repr(align(256))]
    struct Storage([MaybeUninit<u8>; 256]);

    let mut memory = Storage([MaybeUninit::uninit(); 256]);
    let start = memory.0.as_ptr().addr();
    let allocator = Buddy::<_, 1, 4>::try_growing_in(
        BufferSource::new(&mut memory.0),
        BuddyOptions {
            root_order: 8,
            min_order: 4,
        },
    )
    .expect("a four-byte map covers sixteen leaves");
    let mut allocated = [None; 16];
    let mut seed = 0x9E37_79B9u32;
    for _ in 0..512 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let index = (seed >> 28) as usize;
        if let Some((block, request)) = allocated[index].take() {
            // SAFETY: Removing the model entry transfers its unique live owner.
            unsafe { allocator.release(block, request) };
        } else {
            let size = 16 << (seed % 4);
            let layout = Layout::from_size_align(size, 16).expect("representable");
            let request = AllocRequest::try_new(layout).expect("nonempty");
            if let Ok(block) = allocator.try_allocate(request) {
                allocated[index] = Some((block, request));
            }
        }
        let mut leaves = [false; 16];
        for (pointer, request) in allocated.iter().flatten() {
            let offset = pointer.addr().get() - start;
            for leaf in &mut leaves[offset / 16..(offset + request.layout().size()) / 16] {
                assert!(!*leaf);
                *leaf = true;
            }
        }
        let state = allocator.state.borrow();
        let mut expected = [0_u8; 4];
        for order in 4..=8 {
            let mut current = state.lists[order as usize];
            assert_eq!(current.is_some(), state.nonempty & (1 << order) != 0);
            let mut previous = None;
            while let Some(node) = current {
                let offset = node.addr().get() - start;
                assert_eq!(offset % (1 << order), 0);
                for leaf in &mut leaves[offset / 16..(offset + (1 << order)) / 16] {
                    assert!(!*leaf);
                    *leaf = true;
                }
                let (byte, mask) = State::<1, 4>::bit(8, order, offset);
                expected[byte] |= mask;
                if order < 8 {
                    let (peer, bit) = State::<1, 4>::bit(8, order, offset ^ (1 << order));
                    assert_eq!(state.maps[0][peer] & bit, 0);
                }
                // SAFETY: The list and the model identify a fully free node,
                // and no allocation can mutate it during this state borrow.
                let links = unsafe { node.read() };
                assert_eq!(links.prev, previous);
                previous = current;
                current = links.next;
            }
        }
        assert_eq!(expected, state.maps[0]);
        assert!(leaves.iter().all(|&x| x));
    }
    for (block, request) in allocated.into_iter().flatten() {
        // SAFETY: The remaining model entries are unique and live.
        unsafe { allocator.release(block, request) };
    }
}
