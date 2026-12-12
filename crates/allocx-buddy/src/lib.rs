//! A single-extent buddy allocator with intrusive, per-order free lists.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{
    alloc::Layout,
    cell::Cell,
    error::Error,
    fmt::{self, Debug, Display, Formatter},
    mem::{align_of, size_of},
    ptr::NonNull,
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
    MemoryStatsParts, Release,
};
use allocx_source::{Extent, ExtentSource, SourceError};

#[derive(Clone, Copy)]
struct FreeNode {
    next: Option<NonNull<FreeNode>>,
}

/// The root and minimum block sizes for a Buddy allocator.
///
/// The minimum block must fit and align an intrusive free-list link. Both orders must produce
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

/// A single-root buddy allocator over one extent from an explicit source.
pub struct Buddy<S: ExtentSource> {
    source: S,
    extent: Option<Extent>,
    root_size: usize,
    root_order: u32,
    min_order: u32,
    free_lists: [Cell<Option<NonNull<FreeNode>>>; usize::BITS as usize],
    live_blocks: Cell<usize>,
}

impl<S: ExtentSource> Buddy<S> {
    /// Acquires one root extent after validating all options.
    ///
    /// The source must provide a root-sized, root-aligned extent whose address remains stable
    /// while the Buddy and source are moved. Any larger extent tail remains owned by the source
    /// lease and is returned together with the root when this allocator is dropped.
    pub fn try_new_in(source: S, options: BuddyOptions) -> Result<Self, BuddyInitError<S>> {
        let (root_size, root_request) = match Self::validated_root(options) {
            Ok(validated) => validated,
            Err(error) => return Err(BuddyInitError { source, error }),
        };
        let mut source = source;
        let extent = match source.try_acquire(root_request) {
            Ok(extent) => extent,
            Err(error) => {
                return Err(BuddyInitError {
                    source,
                    error: Self::map_source_error(error),
                });
            }
        };
        let root = extent.base();
        if extent.len() < root_size || root.as_ptr().align_offset(root_size) != 0 {
            // SAFETY: The source returned this unique extent and no block has been derived from it.
            unsafe { source.release_extent(extent) };
            return Err(BuddyInitError {
                source,
                error: AllocError::corrupt_state(),
            });
        }

        let buddy = Self {
            source,
            extent: Some(extent),
            root_size,
            root_order: options.root_order,
            min_order: options.min_order,
            free_lists: [const { Cell::new(None) }; usize::BITS as usize],
            live_blocks: Cell::new(0),
        };
        buddy.push_free(options.root_order, root);
        Ok(buddy)
    }

    /// Returns the bytes managed by the root block.
    pub const fn capacity(&self) -> usize {
        self.root_size
    }

    /// Returns the number of blocks with live logical owners.
    pub fn live_blocks(&self) -> usize {
        self.live_blocks.get()
    }

    fn validated_root(options: BuddyOptions) -> Result<(usize, AllocRequest), AllocError> {
        let root_size = 1usize
            .checked_shl(options.root_order)
            .ok_or(AllocError::unsupported_layout())?;
        let min_size = 1usize
            .checked_shl(options.min_order)
            .ok_or(AllocError::unsupported_layout())?;
        if options.min_order > options.root_order
            || min_size < size_of::<FreeNode>()
            || min_size < align_of::<FreeNode>()
        {
            return Err(AllocError::unsupported_layout());
        }
        let root_layout = Layout::from_size_align(root_size, root_size)
            .map_err(|_| AllocError::unsupported_layout())?;
        let root_request =
            AllocRequest::try_new(root_layout).map_err(|_| AllocError::unsupported_layout())?;
        Ok((root_size, root_request))
    }

    fn map_source_error(error: SourceError) -> AllocError {
        match error {
            SourceError::Exhausted => AllocError::exhausted(),
            SourceError::Unsupported => AllocError::unsupported_layout(),
            SourceError::Backend { domain, code } => AllocError::backend(domain, code),
            _ => AllocError::corrupt_state(),
        }
    }

    fn free_list(&self, order: u32) -> &Cell<Option<NonNull<FreeNode>>> {
        // SAFETY: Every call uses an order validated against the root order, which is less than
        // usize::BITS; the fixed array contains one head for each representable order.
        unsafe { self.free_lists.get_unchecked(order as usize) }
    }

    fn push_free(&self, order: u32, block: NonNull<u8>) {
        let node = block.cast::<FreeNode>();
        let next = self.free_list(order).get();
        // SAFETY: A free block is at least one FreeNode in size and its order alignment meets
        // FreeNode alignment. The node is stored inside its own provenance-carrying extent.
        unsafe { node.as_ptr().write(FreeNode { next }) };
        self.free_list(order).set(Some(node));
    }

    fn pop_free(&self, order: u32) -> Option<NonNull<u8>> {
        let head = self.free_list(order).get()?;
        // SAFETY: Every list node was written by push_free into a live free block and remains
        // within the uniquely held extent until it is removed from this list.
        let next = unsafe { head.as_ptr().read().next };
        self.free_list(order).set(next);
        Some(head.cast())
    }

    fn remove_free(&self, order: u32, target: NonNull<u8>) -> bool {
        let mut previous: Option<NonNull<FreeNode>> = None;
        let mut current = self.free_list(order).get();
        while let Some(node) = current {
            // SAFETY: Every node in this list was initialized by push_free and remains in the
            // extent until removed.
            let next = unsafe { node.as_ptr().read().next };
            if node.cast::<u8>() == target {
                if let Some(previous) = previous {
                    // SAFETY: previous is a node in this same live list; rewriting its single
                    // link skips the removed node without touching payload bytes.
                    unsafe { previous.as_ptr().write(FreeNode { next }) };
                } else {
                    self.free_list(order).set(next);
                }
                return true;
            }
            previous = Some(node);
            current = next;
        }
        false
    }

    fn required_order(&self, request: AllocRequest) -> Result<u32, AllocError> {
        let layout = request.layout();
        if layout.align() > self.root_size {
            return Err(AllocError::unsupported_layout());
        }
        let minimum_size = 1usize << self.min_order;
        let required_size = layout.size().max(layout.align()).max(minimum_size);
        let block_size = required_size
            .checked_next_power_of_two()
            .ok_or(AllocError::unsupported_layout())?;
        if block_size > self.root_size {
            return Err(AllocError::unsupported_layout());
        }
        Ok(block_size.trailing_zeros())
    }

    fn block_size(order: u32) -> usize {
        1usize << order
    }
}

impl<S: ExtentSource> Drop for Buddy<S> {
    fn drop(&mut self) {
        if self.live_blocks.get() == 0
            && let Some(extent) = self.extent.take()
        {
            // SAFETY: This is the unique extent acquired during construction, and zero live
            // blocks proves no derived allocation remains logically owned.
            unsafe { self.source.release_extent(extent) };
        }
    }
}

// SAFETY: Moving the source and its extent owner together preserves the extent's address. All
// intrusive pointers refer only into that source-owned extent, and S: Send transfers its
// exclusive allocation domain without sharing it between threads.
unsafe impl<S: ExtentSource + Send> Send for Buddy<S> {}

// SAFETY: The free lists partition the root extent into disjoint blocks. Allocation checks all
// fallible metadata before removing a block; split/merge operations preserve provenance and do
// not acquire memory. Cell keeps this single-threaded allocator from being Sync.
unsafe impl<S: ExtentSource> Allocate for Buddy<S> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let target_order = self.required_order(request)?;
        let next_live = self
            .live_blocks
            .get()
            .checked_add(1)
            .ok_or(AllocError::metadata_exhausted())?;
        let mut found_order = target_order;
        while found_order <= self.root_order && self.free_list(found_order).get().is_none() {
            found_order += 1;
        }
        if found_order > self.root_order {
            return Err(AllocError::exhausted());
        }
        let Some(block) = self.pop_free(found_order) else {
            return Err(AllocError::corrupt_state());
        };
        while found_order > target_order {
            found_order -= 1;
            let right_offset = Self::block_size(found_order);
            // SAFETY: The selected free block has the previous order's size, so its right half
            // starts within that block and preserves the root extent's pointer provenance.
            let right = unsafe { NonNull::new_unchecked(block.as_ptr().add(right_offset)) };
            self.push_free(found_order, right);
        }
        self.live_blocks.set(next_live);
        Ok(block)
    }
}

// SAFETY: Core requires the exact original request and unique live block. A released block is
// merged only with a same-order free buddy, then reinserted without allocation or user code.
unsafe impl<S: ExtentSource> Release for Buddy<S> {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        let Ok(mut order) = self.required_order(request) else {
            return;
        };
        let Some(next_live) = self.live_blocks.get().checked_sub(1) else {
            return;
        };
        let Some(extent) = self.extent.as_ref() else {
            return;
        };
        let root = extent.base();
        let mut offset = pointer.as_ptr() as usize - root.as_ptr() as usize;
        let root_pointer = root.as_ptr();
        while order < self.root_order {
            let block_size = Self::block_size(order);
            let buddy_offset = offset ^ block_size;
            // SAFETY: buddy_offset is less than the root size for every order below root order;
            // deriving it from the extent base retains provenance.
            let buddy = unsafe { NonNull::new_unchecked(root_pointer.add(buddy_offset)) };
            if !self.remove_free(order, buddy) {
                break;
            }
            offset = offset.min(buddy_offset);
            order += 1;
        }
        // SAFETY: The merged offset is the start of a block contained in the root extent.
        let merged = unsafe { NonNull::new_unchecked(root_pointer.add(offset)) };
        self.push_free(order, merged);
        self.live_blocks.set(next_live);
    }
}

impl<S: ExtentSource> Inspect for Buddy<S> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_blocks: Some(self.live_blocks.get()),
            retained_bytes: Some(self.root_size),
            ..MemoryStatsParts::default()
        });
        output.push_node("allocx-buddy::Buddy", None, parent, stats);
    }
}
