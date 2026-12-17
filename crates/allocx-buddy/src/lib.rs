//! Bounded multi-root buddy allocation with explicit metadata placement.
//!
//! The source supplies data leases. The metadata policy separately reserves
//! the complete table once, without a global heap fallback.
//!
//! ```
//! use allocx_buddy::{Borrowed, Buddy, BuddyOptions, Geometry, Inline4K, Native};
//! use allocx_buffer::BufferSource;
//! use allocx_source::SourceOutcome;
//! use core::mem::MaybeUninit;
//!
//! #[repr(align(4096))]
//! struct Page([MaybeUninit<u8>; 4096]);
//! let mut page = Page([MaybeUninit::uninit(); 4096]);
//! let g = Geometry::try_new(BuddyOptions { root_order: 12, min_order: 4 }, 1).expect("4 KiB");
//! let source = BufferSource::new(&mut page.0);
//! let a = Buddy::try_new_in(source, g, Inline4K::new()).expect("inline");
//! let SourceOutcome::Released((source, _)) = a.try_into_parts() else { panic!("busy") };
//! let plan = g.metadata_plan::<Native>().expect("native links");
//! let mut bytes = [MaybeUninit::uninit(); 512];
//! let prefix = bytes.as_ptr().align_offset(plan.layout.align());
//! let buf = &mut bytes[prefix..prefix + plan.layout.size()];
//! let b = Buddy::try_new_in(source, g, Borrowed::<Native>::new(buf)).expect("borrowed");
//! assert_eq!(b.metadata_usage().external_bytes, plan.layout.size());
//! ```
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

mod engine;
mod geometry;
mod storage;

pub use geometry::{
    BuddyOptions, Geometry, Index16, Index32, Links, MetadataPlan, Native, Offsets,
};
pub use storage::{
    Allocated, Borrowed, Budget, BudgetedDirectory, InitStage, Inline, Inline4K, Inline64K,
    Metadata, StorageKind,
};

use core::{
    cell::RefCell,
    error::Error,
    fmt::{self, Debug, Display, Formatter},
    mem::size_of,
    num::NonZeroUsize,
    ptr::NonNull,
    slice::from_ref,
};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput,
    LiveBlock, LiveSlot, MemoryStats, MemoryStatsParts, Release, ResizeRange, Trim, TrimError,
    TrimReport, replace_via_copy, validate_resize_ranges,
};
use allocx_source::{ExtentSource, PurgeStep, ReclaimFree, SourceError, SourceOutcome};
use engine::State;

/// Construction did not publish a domain. Both of the original inputs can
/// be recovered, even when the first data lease failed after binding a table.
pub struct BuddyInitError<S, M> {
    source: S,
    input: M,
    error: AllocError,
    stage: InitStage,
    budget: Option<Budget>,
}

impl<S, M> BuddyInitError<S, M> {
    /// Original allocation error, including any backend namespace.
    pub const fn alloc_error(&self) -> AllocError {
        self.error
    }

    /// Indicates which domain or budget rejected the request.
    pub const fn stage(&self) -> InitStage {
        self.stage
    }

    /// Details for an inline count or borrowed layout mismatch.
    pub const fn budget(&self) -> Option<Budget> {
        self.budget
    }

    /// Takes back the source and unbound policy.
    pub fn into_parts(self) -> (S, M) {
        (self.source, self.input)
    }
}

impl<S, M> Display for BuddyInitError<S, M> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:?}: {}", self.stage, self.error)
    }
}

impl<S, M> Debug for BuddyInitError<S, M> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BuddyInitError")
            .field("stage", &self.stage)
            .field("budget", &self.budget)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl<S, M> Error for BuddyInitError<S, M> {}

/// Measured in logical bytes, not upstream rounding, residency or RSS.
/// Add handle and external bytes once; control is already in the handle.
#[derive(Clone, Copy, Debug)]
pub struct MetadataUsage {
    /// Storage location.
    pub kind: StorageKind,
    /// Exact minimum table for this geometry and encoding.
    pub plan: MetadataPlan,
    /// Currently held root leases.
    pub active_roots: usize,
    /// Actual table budget including overprovisioning.
    pub reserved_bytes: usize,
    /// Scalar control including enabled diagnostics.
    pub control_bytes: usize,
    /// Full movable handle including source and policy owner.
    pub handle_bytes: usize,
    /// Original external slice length or exact allocator request; zero for inline.
    pub external_bytes: usize,
    /// Total data lease lengths including unused tails, excluding metadata.
    pub retained_bytes: usize,
}

/// A movable, single-threaded domain. The nonempty mask and the intrusive
/// lists span all roots; sibling tests never cross a lease boundary.
///
/// A table borrow must outlive the engine, and the bytes cannot be accessed
/// through the caller until it has gone away:
///
/// ```compile_fail,E0515
/// use allocx_buddy::{Borrowed, Native};
/// use core::mem::MaybeUninit;
/// fn dangling() -> Borrowed<'static, Native> {
///     let mut buffer = [MaybeUninit::uninit(); 512];
///     Borrowed::new(&mut buffer)
/// }
/// ```
///
/// ```compile_fail,E0506
/// use allocx_buddy::{Borrowed, Buddy, Geometry, Native};
/// use allocx_source::ExtentSource;
/// use core::mem::MaybeUninit;
/// fn alias<S: ExtentSource>(source: S, g: Geometry, buf: &mut [MaybeUninit<u8>]) {
///     let b = Buddy::try_new_in(source, g, Borrowed::<Native>::new(buf)).expect("valid");
///     buf[0] = MaybeUninit::new(0);
///     drop(b);
/// }
/// ```
///
/// Neither a thread-local source nor a thread-local metadata allocator can
/// become transferable just by placing it in Buddy:
///
/// ```compile_fail,E0277
/// use allocx_buddy::{Buddy, Inline4K};
/// use allocx_source::ExtentSource;
/// fn check<S: ExtentSource>() {
///     fn send<T: Send>() {}
///     send::<Buddy<S, Inline4K>>();
/// }
/// ```
///
/// ```compile_fail,E0277
/// use allocx_buddy::{Allocated, Buddy};
/// use allocx_buffer::BufferSource;
/// use allocx_core::Release;
/// fn check<A: Release>() {
///     fn send<T: Send>() {}
///     send::<Buddy<BufferSource<'static>, Allocated<A>>>();
/// }
/// ```
///
/// ```compile_fail,E0277
/// use allocx_buddy::{Buddy, Inline4K};
/// use allocx_buffer::BufferSource;
/// fn sync<T: Sync>() {}
/// sync::<Buddy<BufferSource<'static>, Inline4K>>();
/// ```
pub struct Buddy<S: ExtentSource, M: Metadata> {
    source: RefCell<Option<S>>,
    state: RefCell<State<M::Bound>>,
    geometry: Geometry,
}

impl<S: ExtentSource, M: Metadata> Buddy<S, M> {
    /// Binds storage before acquiring the first whole data lease. Only the
    /// extent source is consulted on later growth, up to the root limit.
    pub fn try_new_in(
        mut source: S,
        geometry: Geometry,
        input: M,
    ) -> Result<Self, BuddyInitError<S, M>> {
        let storage = match input.bind(geometry) {
            Ok(storage) => storage,
            Err((input, failure)) => {
                return Err(BuddyInitError {
                    source,
                    input,
                    stage: failure.stage,
                    error: failure.error,
                    budget: failure.budget,
                });
            }
        };
        let mut state = State::new(storage);
        let extent = match source.try_acquire(geometry.request()) {
            Ok(extent) => extent,
            Err(error) => {
                return Err(BuddyInitError {
                    source,
                    input: state.recover(),
                    stage: InitStage::Source,
                    error: error.alloc_error(),
                    budget: None,
                });
            }
        };
        if let Err(extent) = state.view(geometry.options()).publish(extent) {
            // SAFETY: Rejected before publishing a slot or deriving a block (C4,C6).
            unsafe { source.release_extent(extent) };
            return Err(BuddyInitError {
                source,
                input: state.recover(),
                stage: InitStage::Publication,
                error: AllocError::corrupt_state(),
                budget: None,
            });
        }
        Ok(Self {
            source: RefCell::new(Some(source)),
            state: RefCell::new(state),
            geometry,
        })
    }

    #[inline]
    fn order(&self, request: AllocRequest) -> Result<u32, AllocError> {
        let layout = request.layout();
        let size = layout.size().max(layout.align());
        if size > self.geometry.request().layout().size() {
            return Err(AllocError::unsupported_layout());
        }
        // Requests are nonempty; avoid rounding to a power only to
        // immediately recover its logarithm.
        Ok((usize::BITS - (size - 1).leading_zeros()).max(self.geometry.options().min_order))
    }

    #[inline(never)]
    fn return_block(&self, pointer: NonNull<u8>, request: AllocRequest) {
        if let Ok(order) = self.order(request) {
            self.state
                .borrow_mut()
                .view(self.geometry.options())
                .release(pointer.addr().get(), order);
        }
    }

    // Do not duplicate directory validation in every inlined caller.
    #[inline(never)]
    fn renew(&self, address: usize, order: u32) -> Result<NonNull<u8>, AllocError> {
        // Reject acquisition/return reentry just like allocation. No source
        // callback is needed and all surviving bytes stay in place (C8).
        let source = self
            .source
            .try_borrow_mut()
            .map_err(|_| AllocError::would_block())?;
        if source.is_none() {
            return Err(AllocError::corrupt_state());
        }
        self.state
            .try_borrow_mut()
            .map_err(|_| AllocError::would_block())?
            .view(self.geometry.options())
            .live_block(address, order)
            .ok_or(AllocError::corrupt_state())
    }

    #[inline(never)]
    unsafe fn replace_moved(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        // SAFETY: The caller still holds the exact current allocation.
        unsafe { replace_via_copy(self, current, goal, ranges) }
    }

    #[inline(always)]
    fn stationary_order(
        &self,
        address: usize,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<Option<u32>, AllocError> {
        let old_size = old.layout().size().max(old.layout().align());
        if old_size > self.geometry.request().layout().size() {
            return Err(AllocError::corrupt_state());
        }
        let Ok(order) = self.order(new) else {
            return Ok(None);
        };
        // For t > min, precisely (2^(t-1), 2^t] maps to t. At the
        // minimum order all smaller positive requests belong to it too.
        let block = 1usize << order;
        if old_size > block
            || (order != self.geometry.options().min_order && old_size <= block / 2)
            || !address.is_multiple_of(new.layout().align())
            || ranges
                .iter()
                .any(|r| r.len != 0 && r.source_offset != r.destination_offset)
        {
            return Ok(None);
        }
        Ok(Some(order))
    }

    /// Actual reservation and minimum plan, without an upstream allocation.
    pub fn metadata_usage(&self) -> MetadataUsage {
        let state = self.state.borrow();
        let reserved_bytes = state.reserved();
        MetadataUsage {
            kind: M::KIND,
            plan: self
                .geometry
                .metadata_plan::<M::Code>()
                .expect("validated before binding"),
            active_roots: state.root_count(),
            reserved_bytes,
            control_bytes: state.control_bytes(),
            handle_bytes: size_of::<Self>(),
            external_bytes: if M::KIND == StorageKind::Inline {
                0
            } else {
                reserved_bytes
            },
            retained_bytes: state.retained(),
        }
    }

    /// Number of currently leased roots.
    pub fn root_count(&self) -> usize {
        self.state.borrow().root_count()
    }

    /// Managed bytes, excluding excess tails in the source leases.
    pub fn capacity(&self) -> usize {
        self.root_count() << self.geometry.options().root_order
    }

    /// Current live block count.
    pub fn live_blocks(&self) -> usize {
        self.state.borrow().blocks()
    }

    /// Number of same-order buddy membership tests during coalescing.
    #[cfg(feature = "diagnostics")]
    pub fn membership_checks(&self) -> usize {
        self.state.borrow().checks()
    }

    /// Patricia branches visited by explicit block lookups, excluding
    /// insertion and deletion work at lease boundaries.
    #[cfg(feature = "diagnostics")]
    pub fn lookup_branches(&self) -> usize {
        self.state.borrow().branches()
    }

    /// Reclaims only source-owned free pages, separately from returning roots.
    pub fn try_reclaim_free(&mut self, target: usize) -> Result<S::Report, S::Error>
    where
        S: ReclaimFree,
    {
        self.source
            .get_mut()
            .as_mut()
            .expect("present until consumption")
            .try_reclaim_free(target)
    }

    /// Runs a bounded source maintenance step without returning any leases.
    pub fn try_purge_step(&mut self, limits: S::Limits) -> Result<S::Report, S::Error>
    where
        S: PurgeStep,
    {
        self.source
            .get_mut()
            .as_mut()
            .expect("present until consumption")
            .try_purge_step(limits)
    }

    /// With no live blocks, returns all leases and unbinds the table before
    /// returning both original inputs. A busy engine remains usable.
    pub fn try_into_parts(mut self) -> SourceOutcome<(S, M), Self> {
        if self.live_blocks() == 0
            && self.try_trim(usize::MAX).is_ok()
            && self.root_count() == 0
            && let Some(source) = self.source.get_mut().take()
        {
            return SourceOutcome::Released((source, self.state.get_mut().recover()));
        }
        SourceOutcome::Busy(self)
    }

    #[inline(never)]
    fn allocate_order(&self, target: u32) -> Result<NonNull<u8>, AllocError> {
        let mut source = self
            .source
            .try_borrow_mut()
            .map_err(|_| AllocError::would_block())?;
        if let Some(block) = self
            .state
            .borrow_mut()
            .view(self.geometry.options())
            .allocate(target)?
        {
            return Ok(block);
        }
        self.grow(source.as_mut().ok_or(AllocError::corrupt_state())?, target)
    }

    #[cold]
    fn grow(&self, source: &mut S, target: u32) -> Result<NonNull<u8>, AllocError> {
        if self.root_count() == self.geometry.root_limit() {
            return Err(AllocError::exhausted());
        }
        let extent = source
            .try_acquire(self.geometry.request())
            .map_err(SourceError::alloc_error)?;
        let mut state = self.state.borrow_mut();
        let mut view = state.view(self.geometry.options());
        if view.choices(target) != 0 {
            drop(state);
            // SAFETY: Reentrant release freed space. No derived owner exists.
            unsafe { source.release_extent(extent) };
        } else if let Err(extent) = view.publish(extent) {
            drop(state);
            // SAFETY: Rejection preceded publication. No engine borrow crosses
            // the source callback, which may release an unrelated live block.
            unsafe { source.release_extent(extent) };
            return Err(AllocError::corrupt_state());
        } else {
            drop(state);
        }
        self.state
            .borrow_mut()
            .view(self.geometry.options())
            .allocate(target)?
            .ok_or(AllocError::corrupt_state())
    }
}

impl<S: ExtentSource, M: Metadata> Drop for Buddy<S, M> {
    fn drop(&mut self) {
        let _ = self.try_trim(usize::MAX);
    }
}

// SAFETY: Only stable data leases are linked. External metadata either moves
// its exclusive borrow or its exact owning allocator. The sealed policies
// cannot contain other thread-affine state; Inline has no self-reference.
// RefCell keeps the domain !Sync (C10,C11).
unsafe impl<S: ExtentSource + Send, M: Metadata + Send> Send for Buddy<S, M> {}

// SAFETY: Checked classes and exact free membership keep blocks aligned
// and disjoint. No table borrow crosses a source callback (C1–C4).
unsafe impl<S: ExtentSource, M: Metadata> Allocate for Buddy<S, M> {
    // Let an exact caller discard the record fields it already knows
    // without inlining the free-list walk.
    #[inline(always)]
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        let target = self.order(request)?;
        let pointer = self.allocate_order(target)?;
        let requested = request.layout().size();
        let ceiling = goal.ceiling();
        let granted = if ceiling == requested {
            requested
        } else {
            ceiling.min(1usize << target)
        };
        // SAFETY: The chosen order is fully isolated from other blocks and free lists.
        Ok(unsafe { LiveBlock::issue(pointer, goal, granted) })
    }

    #[inline(always)]
    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        ceiling: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        let order = self.order(request)?;
        let granted = ceiling.map_or(request.layout().size(), |limit| limit.get().min(1 << order));
        // SAFETY: The caller guarantees an empty slot and validated ceiling. The
        // selected order holds at least the request and excludes every neighbor.
        let pending = unsafe { slot.prepare(request, granted) };
        let pointer = self.allocate_order(order)?;
        // SAFETY: This is the newly occupied block of the chosen order.
        unsafe { pending.publish(pointer) };
        Ok(())
    }
}

// SAFETY: C5 gives an exact request and live domain. No upstream call or
// allocation occurs while coalescing, and all reads are of free nodes (C6,C7).
unsafe impl<S: ExtentSource, M: Metadata> Release for Buddy<S, M> {
    #[inline(always)]
    unsafe fn release(&self, current: LiveBlock) {
        self.return_block(current.pointer(), current.request());
    }

    #[inline(always)]
    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        // SAFETY: The caller transfers this domain's sole live owner. Retirement
        // uses the original request and calls the same non-unwinding release.
        unsafe { slot.retire_with(|pointer, request| self.return_block(pointer, request)) };
    }

    #[inline(always)]
    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        let address = current.pointer().addr().get();
        let old = current.request();
        let new = goal.request();
        let Some(order) = self.stationary_order(address, old, new, ranges)? else {
            // SAFETY: No mutation yet. Transfer the same record and mapping.
            return unsafe { self.replace_moved(current, goal, ranges) };
        };
        // The same Core predicate, with a statically single segment when
        // there cannot be pairwise intersections.
        match ranges {
            [one] => validate_resize_ranges(current, goal, from_ref(one))?,
            _ => validate_resize_ranges(current, goal, ranges)?,
        }
        let pointer = self.renew(address, order)?;
        let minimum = new.layout().size();
        let granted = if goal.ceiling() == minimum {
            minimum
        } else {
            goal.ceiling().min(1usize << order)
        };
        // SAFETY: Every preserved byte remains stationary, and renewal
        // derived this fresh base from the full backing allocation.
        *current = unsafe { LiveBlock::issue(pointer, goal, granted) };
        Ok(())
    }
}

// SAFETY: Only fully detached, empty roots are returned (C9).
unsafe impl<S: ExtentSource, M: Metadata> Trim for Buddy<S, M> {
    fn try_trim(&mut self, target: usize) -> Result<TrimReport, TrimError> {
        let mut report = TrimReport::default();
        while report.bytes_released() < target {
            let Some(source) = self.source.get_mut().as_mut() else {
                break;
            };
            let Some(extent) = self
                .state
                .get_mut()
                .view(self.geometry.options())
                .take_empty()
                .map_err(|error| TrimError::new(report, error))?
            else {
                break;
            };
            report = TrimReport::new(
                report.bytes_released() + extent.len(),
                report.blocks_released() + 1,
            );
            // SAFETY: Unlinked the original whole lease before this call.
            unsafe { source.release_extent(extent) };
        }
        Ok(report)
    }
}

impl<S: ExtentSource, M: Metadata> Inspect for Buddy<S, M> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        #[cfg(feature = "inspect-ext")]
        let state = self.state.try_borrow_mut();
        #[cfg(not(feature = "inspect-ext"))]
        let state = self.state.try_borrow();
        let Ok(state) = state else {
            let _node =
                output.push_node("allocx-buddy::Buddy", None, parent, MemoryStats::default());
            #[cfg(feature = "inspect-ext")]
            if let Some(node) = _node {
                use allocx_core::diagnostics::{Reading, Reason, Window};
                use diag::{
                    BRANCHES, CHECKS, FREE_BLOCKS, FREE_BYTES, LARGEST_BLOCK, MERGES, SPLITS,
                };
                for def in [&LARGEST_BLOCK, &SPLITS, &MERGES, &CHECKS, &BRANCHES] {
                    output.record(node, def, Reading::Unavailable(Reason::Busy), Window::Node);
                }
                for def in [&FREE_BLOCKS, &FREE_BYTES] {
                    if output.requested(def, true) {
                        output.record(node, def, Reading::Unavailable(Reason::Busy), Window::Node);
                    }
                }
            }
            return;
        };
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_blocks: Some(state.blocks()),
            retained_bytes: Some(state.retained()),
            ..MemoryStatsParts::default()
        });
        let _node = output.push_node("allocx-buddy::Buddy", None, parent, stats);
        #[cfg(feature = "inspect-ext")]
        if let Some(node) = _node
            && output.diagnostic_report().is_some()
        {
            let mut state = state;
            state.view(self.geometry.options()).export(output, node);
        }
    }
}

#[cfg(test)]
mod tests {
    use core::{alloc::Layout, mem::MaybeUninit, ptr::NonNull};

    use allocx_buffer::BufferSource;
    use allocx_core::{
        AllocError, AllocRequest, Allocate, Lease, LiveBlock, Release, ResizeRange, Trim,
        TrimReport, validate_resize_ranges,
    };
    use allocx_quota::{Book, BudgetLimits};
    use allocx_source::{BoundedExtentSource, BudgetedExtents, Extent, ExtentSource, SourceError};

    use crate::{
        Allocated, Borrowed, Buddy, BuddyOptions, Geometry, Index16, Index32, Inline, Metadata,
        Native,
    };

    #[repr(align(256))]
    struct Memory([MaybeUninit<u8>; 768]);

    struct Pool<'a> {
        sources: [BufferSource<'a>; 3],
        start: usize,
    }

    impl<'a> Pool<'a> {
        fn new(memory: &'a mut Memory) -> Self {
            let start = memory.0.as_ptr().addr();
            let (parts, _) = memory.0.as_chunks_mut::<256>();
            let [a, b, c] = parts else {
                panic!("three roots")
            };
            Self {
                start,
                sources: [
                    BufferSource::new(a),
                    BufferSource::new(b),
                    BufferSource::new(c),
                ],
            }
        }
    }

    // SAFETY: The three disjoint buffers retain their exclusive borrows and
    // exact source identity until the engine ends.
    unsafe impl ExtentSource for Pool<'_> {
        fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError> {
            self.sources
                .iter_mut()
                .find(|s| !s.is_leased())
                .ok_or(SourceError::Exhausted)?
                .try_acquire(request)
        }

        unsafe fn release_extent(&mut self, extent: Extent) {
            let i = (extent.base().addr().get() - self.start) / 256;
            // SAFETY: Disjoint aligned ranges identify the exact issuer.
            unsafe { self.sources[i].release_extent(extent) };
        }
    }

    // SAFETY: Only one independent 256 B slice can be lent per acquisition.
    unsafe impl BoundedExtentSource for Pool<'_> {
        fn max_extent_len(&self, request: AllocRequest) -> Result<usize, SourceError> {
            self.sources
                .iter()
                .find(|s| !s.is_leased())
                .ok_or(SourceError::Exhausted)?
                .max_extent_len(request)
        }
    }

    fn request(size: usize) -> AllocRequest {
        AllocRequest::try_new(Layout::from_size_align(size, 16).expect("size class"))
            .expect("nonzero")
    }

    fn geometry(max: u32, roots: usize) -> Geometry {
        Geometry::try_new(
            BuddyOptions {
                root_order: max,
                min_order: 4,
            },
            roots,
        )
        .expect("valid tree")
    }

    fn model<M: Metadata>(input: M) -> u64 {
        let mut memory = Memory([MaybeUninit::uninit(); 768]);
        let start = memory.0.as_ptr().addr();
        let geometry = geometry(8, 3);
        let mut buddy = Buddy::try_new_in(Pool::new(&mut memory), geometry, input).expect("model");
        let mut owners: [Option<LiveBlock>; 48] = [const { None }; 48];
        let mut len = 0;
        let mut seed = 0x9E37_79B9u32;
        let mut trace = 0u64;
        let steps = if cfg!(miri) { 64 } else { 2048 };
        for step in 0..steps {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            if step % 71 == 70 {
                let report = buddy.try_trim(1).expect("return one empty root");
                assert!(report.bytes_released() == 0 || report.bytes_released() == 256);
            } else if len != 0 && (seed >> 28) < 7 {
                let i = seed as usize % len;
                let pointer = owners[i].take().expect("owned");
                len -= 1;
                owners[i] = owners[len].take();
                // SAFETY: Removing this unique owner supplies the same exact request.
                unsafe { buddy.release(pointer) };
            } else {
                let size = if step < 24 {
                    16
                } else {
                    16 << ((seed >> 4) % 5)
                };
                match buddy.try_allocate(request(size).exact()) {
                    Ok(pointer) => {
                        trace = trace.rotate_left(5)
                            ^ ((pointer.pointer().addr().get() - start) as u64);
                        owners[len] = Some(pointer);
                        len += 1;
                    }
                    Err(error) => assert_eq!(error, AllocError::exhausted()),
                }
            }
            buddy
                .state
                .get_mut()
                .view(geometry.options())
                .audit(&owners[..len]);
        }
        for pointer in owners.into_iter().flatten() {
            // SAFETY: These are the remaining unique live owners.
            unsafe { buddy.release(pointer) };
        }
        let _ = buddy.try_trim(usize::MAX).expect("drain");
        buddy.state.get_mut().view(geometry.options()).audit(&[]);
        trace
    }

    #[test]
    fn all_policies_and_encodings_preserve_cross_root_model() {
        let reference = model(Inline::<3, 4, 5>::new());
        assert_eq!(model(Inline::<3, 9, 7, Index16>::new()), reference);
        let mut mem = Memory([MaybeUninit::uninit(); 768]);
        assert_eq!(model(Borrowed::<Index32>::new(&mut mem.0)), reference);
        let upstream = Buddy::try_new_in(
            BufferSource::new(&mut mem.0),
            geometry(8, 1),
            Inline::<1, 4, 5>::new(),
        )
        .expect("upstream");
        assert_eq!(model(Allocated::<_, Native>::new(&upstream)), reference);
        assert_eq!(upstream.live_blocks(), 0);
    }

    fn resize_model<M: Metadata>(input: M) {
        let mut memory = Memory([MaybeUninit::uninit(); 768]);
        let geometry = geometry(8, 3);
        let mut buddy =
            Buddy::try_new_in(Pool::new(&mut memory), geometry, input).expect("multi-root model");
        let full = request(256);
        let first = buddy.try_allocate(full.exact()).expect("first root");
        let old = request(17);
        let new = request(32);
        let left = buddy.try_allocate(new.exact()).expect("left sibling");
        let mut right = buddy.try_allocate(old.exact()).expect("right sibling");
        assert_eq!(buddy.root_count(), 2);
        assert_eq!(
            right.pointer().addr().get(),
            left.pointer().addr().get() + 32
        );
        let range = ResizeRange {
            source_offset: 0,
            destination_offset: 0,
            len: 17,
        };
        // SAFETY: Each pointer owns a distinct block. The reborrow is over
        // exactly the original initialized bytes, ending before resize. Only
        // the returned owner accesses the tail, and the left borrow remains live.
        unsafe {
            left.pointer().write(73);
            let neighbor = left.pointer().as_ref();
            right.pointer().write_bytes(89, 17);
            let narrow = NonNull::from(&mut *right.pointer().cast::<[u8; 17]>().as_ptr()).cast();
            buddy
                .try_resize(&mut right, new.exact(), &[range])
                .expect("same order");
            let grown = right.pointer();
            assert_eq!(grown, narrow);
            grown.add(17).write_bytes(9, 15);
            assert_eq!(grown.add(16).read(), 89);
            assert_eq!(grown.add(31).read(), 9);
            assert_eq!(*neighbor, 73);
            let owners = [Some(first), Some(left), Some(right)];
            buddy
                .state
                .get_mut()
                .view(geometry.options())
                .audit(&owners);
            for owner in owners.into_iter().flatten() {
                buddy.release(owner);
            }
        }
        assert_eq!(buddy.try_trim(usize::MAX), Ok(TrimReport::new(512, 2)));
    }

    #[test]
    fn resize_in_second_root_uses_its_lease_under_every_policy() {
        resize_model(Inline::<3, 4, 5>::new());
        let mut mem = Memory([MaybeUninit::uninit(); 768]);
        resize_model(Borrowed::<Index16>::new(&mut mem.0));
        let upstream = Buddy::try_new_in(
            BufferSource::new(&mut mem.0),
            geometry(8, 1),
            Inline::<1, 4, 5>::new(),
        )
        .expect("separate metadata domain");
        resize_model(Allocated::<_, Index32>::new(&upstream));
        assert_eq!(upstream.live_blocks(), 0);
    }

    #[test]
    fn resize_filters_contradictory_metadata_and_bad_ranges_without_forging_owners() {
        let mut memory = Memory([MaybeUninit::uninit(); 768]);
        let g = geometry(8, 3);
        let mut buddy = Buddy::try_new_in(Pool::new(&mut memory), g, Inline::<3, 4, 5>::new())
            .expect("checked geometry");
        let old = request(17);
        let new = request(32);
        let ptr = buddy.try_allocate(old.exact()).expect("first block");
        let addr = ptr.pointer().addr().get();
        let same = |offset, len| ResizeRange {
            source_offset: offset,
            destination_offset: offset,
            len,
        };
        for ranges in [
            &[same(18, 0)][..],
            &[same(16, 2)],
            &[same(usize::MAX, 1)],
            &[same(1, 3), same(3, 2)],
        ] {
            assert_eq!(
                validate_resize_ranges(&ptr, new.exact(), ranges),
                Err(AllocError::corrupt_state())
            );
        }
        assert_eq!(buddy.stationary_order(addr + 1, old, new, &[]), Ok(None));
        let mut view = buddy.state.get_mut().view(g.options());
        assert_eq!(view.live_block(addr, 5), Some(ptr.pointer()));
        assert_eq!(view.live_block(addr + 1, 5), None);
        assert_eq!(view.live_block(addr + 32, 5), None);
        assert_eq!(view.live_block(addr + 256, 5), None);
        // SAFETY: Only numeric candidate checks have run; the original is still live.
        unsafe { buddy.release(ptr) };
    }

    #[test]
    fn every_subset_of_small_trees_preserves_exact_membership() {
        let mut memory = Memory([MaybeUninit::uninit(); 768]);
        let mut owners = [const { None }; 8];
        for depth in 0..=3 {
            let leaves = 1 << depth;
            let geometry = geometry(4 + depth, 1);
            let mut buddy = Buddy::try_new_in(
                BufferSource::new(&mut memory.0),
                geometry,
                Inline::<1, 2, 4, Index16>::new(),
            )
            .expect("small tree");
            for subset in 0..(1usize << leaves) {
                let mut count = 0;
                for slot in &mut owners[..leaves] {
                    *slot = Some(buddy.try_allocate(request(16).exact()).expect("leaf"));
                }
                for i in 0..leaves {
                    if subset & (1 << i) != 0 {
                        owners.swap(count, i);
                        count += 1;
                    } else {
                        // SAFETY: Each excluded leaf is returned exactly once.
                        unsafe { buddy.release(owners[i].take().expect("leaf")) };
                    }
                }
                buddy
                    .state
                    .get_mut()
                    .view(geometry.options())
                    .audit(&owners[..count]);
                for pointer in &mut owners[..count] {
                    // SAFETY: The compacted prefix retains exactly the selected owners.
                    unsafe { buddy.release(pointer.take().expect("remaining leaf")) };
                }
                buddy.state.get_mut().view(geometry.options()).audit(&[]);
            }
        }
    }

    #[test]
    fn trim_keeps_progress_before_rejecting_an_inconsistent_member_bit() {
        let mut memory = Memory([MaybeUninit::uninit(); 768]);
        let g = geometry(8, 3);
        let book = Book::<1>::new(BudgetLimits::unlimited().with_retained(512));
        let pool = BudgetedExtents::new(
            Pool::new(&mut memory),
            book.bind::<Lease>().expect("lease slot"),
        );
        let mut b = Buddy::try_new_in(pool, g, Inline::<3, 4, 5>::new()).expect("two leases");
        let a = b.try_allocate(request(256).exact()).expect("first");
        let c = b.try_allocate(request(256).exact()).expect("second");
        assert_eq!(
            b.try_allocate(request(256).exact()).err(),
            Some(AllocError::quota_exceeded())
        );
        assert_eq!(book.snapshot().retained().held, 512);
        // SAFETY: Both whole roots are uniquely owned.
        unsafe {
            b.release(a);
            b.release(c);
        }
        b.state.get_mut().view(g.options()).spoil_next_empty();
        let err = b.try_trim(usize::MAX).expect_err("second bit missing");
        assert_eq!(err.completed(), TrimReport::new(256, 1));
        assert_eq!(err.cause(), AllocError::corrupt_state());
        assert_eq!(b.root_count(), 1);
        assert_eq!(book.snapshot().retained().held, 256);
    }
}

#[cfg(feature = "inspect-ext")]
mod metric_defs {
    use allocx_core::diagnostic_metrics;

    diagnostic_metrics! {"allocx-buddy";
        LARGEST_BLOCK:"largest_block_bytes",Gauge,Bytes,Scalar,Current;
        FREE_BLOCKS:"free_blocks",Gauge,Blocks,Order,Current;
        FREE_BYTES:"free_block_bytes",Gauge,Bytes,Scalar,Current;
        SPLITS:"split_steps",Counter,Events,Scalar,SinceInit;
        MERGES:"merge_steps",Counter,Events,Scalar,SinceInit;
        CHECKS:"membership_checks",Counter,Events,Scalar,SinceInit;
        BRANCHES:"lookup_branches",Counter,Events,Scalar,SinceInit;
    }
}

#[cfg(feature = "inspect-ext")]
/// Buddy summaries and per-order fragmentation. `FREE_BLOCKS` is keyed by
/// the absolute block-size exponent, not its distance from the minimum order.
/// It shares a selected bitmap scan with `FREE_BYTES`. The latter sums all
/// free blocks; `LARGEST_BLOCK` is the size of one available block.
pub mod diag {
    pub use super::metric_defs::{
        BRANCHES, CHECKS, FREE_BLOCKS, FREE_BYTES, LARGEST_BLOCK, MERGES, SPLITS,
    };
}
