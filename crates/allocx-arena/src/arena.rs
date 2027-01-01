use core::{
    alloc::Layout,
    cell::{Cell, RefCell},
    num::NonZeroUsize,
    ptr::NonNull,
};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput,
    LiveBlock, LiveSlot, MemoryStats, MemoryStatsParts, Release, ResizeRange, Trim, TrimError,
    TrimReport, replace_via_copy, validate_resize_ranges,
};
use allocx_source::{ExtentSource, PurgeStep, ReclaimFree, SourceError, SourceOutcome};

use super::{
    policy::{Bump, Frame, Mark, TailPolicy},
    support::{ArenaInitError, ArenaResetError, ScopeOutcome},
};

use crate::{scope::Scope, state::State};

/// A bump domain with at most N independent, stable leases. Single-buffer
/// construction retains arbitrary alignment and uses the full lease length.
pub struct Arena<S: ExtentSource, P: TailPolicy = Bump, const N: usize = 1> {
    source: RefCell<Option<S>>,
    request: AllocRequest,
    shift: Option<u32>,
    state: RefCell<State<P, N>>,
    depth: Cell<usize>,
    blocked: Cell<usize>,
    #[cfg(feature = "diagnostic-events")]
    blocked_overflow: Cell<bool>,
}

impl<S: ExtentSource, P: TailPolicy> Arena<S, P> {
    /// Acquires a single extent, using all bytes actually granted by the source.
    pub fn try_new_in(
        source: S,
        request: AllocRequest,
        _policy: P,
    ) -> Result<Self, ArenaInitError<S>> {
        Self::init(source, request, None)
    }
}

impl<S: ExtentSource, P: TailPolicy, const N: usize> Arena<S, P, N> {
    /// Uses one initial chunk and grows up to N. Each managed chunk is
    /// 2^chunk_order bytes with matching alignment, independent of lease tails.
    pub fn try_chunked_in(
        source: S,
        chunk_order: u32,
        _policy: P,
    ) -> Result<Self, ArenaInitError<S>> {
        let request = 1usize
            .checked_shl(chunk_order)
            .and_then(|bytes| Layout::from_size_align(bytes, bytes).ok())
            .and_then(|layout| AllocRequest::try_new(layout).ok());
        let Some(request) = request.filter(|_| N != 0) else {
            return Err(ArenaInitError::new(source, SourceError::Unsupported));
        };
        Self::init(source, request, Some(chunk_order))
    }

    fn init(
        mut source: S,
        request: AllocRequest,
        shift: Option<u32>,
    ) -> Result<Self, ArenaInitError<S>> {
        let extent = match source.try_acquire(request) {
            Ok(extent) => extent,
            Err(error) => return Err(ArenaInitError::new(source, error)),
        };
        let mut state = State::empty();
        if let Err(extent) = state.publish(extent, shift) {
            // SAFETY: No block was derived before the lease was rejected.
            unsafe { source.release_extent(extent) };
            return Err(ArenaInitError::new(source, SourceError::Unsupported));
        }
        Ok(Self {
            source: RefCell::new(Some(source)),
            request,
            shift,
            state: RefCell::new(state),
            depth: Cell::new(0),
            blocked: Cell::new(0),
            #[cfg(feature = "diagnostic-events")]
            blocked_overflow: Cell::new(false),
        })
    }

    /// Returns the inline bookkeeping layout, excluding the source handle.
    pub const fn metadata_layout() -> Layout {
        Layout::new::<State<P, N>>()
    }

    /// Managed capacity across all chunks (excluding unused oversized tails).
    pub fn capacity(&self) -> usize {
        self.state.borrow().capacity()
    }

    /// Sum of cursors, including padding and non-reusable holes, but not unused suffixes.
    pub fn used(&self) -> usize {
        self.state.borrow().used()
    }

    /// Number of outstanding logical byte blocks across all domains.
    pub fn live_blocks(&self) -> usize {
        self.state.borrow().live_blocks()
    }

    /// Number of active and spare leases.
    pub fn chunk_count(&self) -> usize {
        self.state.borrow().chunk_count()
    }

    /// Counts frames for which rollback was blocked, even during unwinding.
    pub fn blocked_scopes(&self) -> usize {
        self.blocked.get()
    }

    /// Rewinds all chunks without calling user destructors or returning leases.
    pub fn try_reset(&mut self) -> Result<(), ArenaResetError> {
        let state = self.state.get_mut();
        if state.live_blocks() != 0 {
            return Err(ArenaResetError::OutstandingAllocations);
        }
        state.rewind(&Mark {
            #[cfg(feature = "diagnostic-events")]
            padding: Some(0),
            top: None,
            cursor: 0,
            used: 0,
        });
        Ok(())
    }

    /// Runs a nested allocation domain. R cannot borrow the callback's handle.
    /// Local typed owners run their own destructors; the arena never guesses T.
    pub fn try_scope<R>(
        &mut self,
        f: impl for<'s> FnOnce(&'s Scope<'_, S, P, N>) -> R,
    ) -> Result<ScopeOutcome<R>, AllocError> {
        self.enter(None, f)
    }

    pub(super) fn enter<R>(
        &self,
        parent: Option<&Cell<bool>>,
        f: impl for<'s> FnOnce(&'s Scope<'_, S, P, N>) -> R,
    ) -> Result<ScopeOutcome<R>, AllocError> {
        if self.source.try_borrow().is_err() {
            return Err(AllocError::would_block());
        }
        let depth = self
            .depth
            .get()
            .checked_add(1)
            .ok_or(AllocError::metadata_exhausted())?;
        let mark = self.state.borrow_mut().mark();
        let frame = Scope::new(self, parent, mark, depth);
        self.depth.set(depth);
        let value = f(&frame);
        if frame.can_rewind() {
            Ok(ScopeOutcome::Rewound(value))
        } else {
            Ok(ScopeOutcome::OutstandingAllocations(value))
        }
    }

    #[inline(never)]
    pub(super) fn allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let mut source = self
            .source
            .try_borrow_mut()
            .map_err(|_| AllocError::would_block())?;
        self.check_layout(request)?;
        let depth = self.depth.get();
        let recycle = depth == 0 && self.shift.is_some();
        if let Some(block) = self.state.borrow_mut().allocate(request, recycle, depth) {
            return Ok(block);
        }
        if self.chunk_count() == N {
            return Err(AllocError::exhausted());
        }
        let source = source.as_mut().ok_or(AllocError::corrupt_state())?;
        let extent = source
            .try_acquire(self.request)
            .map_err(SourceError::alloc_error)?;
        let mut state = self.state.borrow_mut();
        if let Some(block) = state.allocate(request, recycle, depth) {
            drop(state);
            // SAFETY: An older chunk became reusable while acquiring the new one.
            unsafe { source.release_extent(extent) };
            return Ok(block);
        }
        if let Err(extent) = state.publish(extent, self.shift) {
            drop(state);
            // SAFETY: Rejected publication never transferred a derived block.
            unsafe { source.release_extent(extent) };
            return Err(AllocError::corrupt_state());
        }
        if let Some(block) = state.allocate(request, recycle, depth) {
            return Ok(block);
        }
        // A reacquired single-buffer lease can have a different alignment or
        // usable length. Return the untouched spare on failure (C4).
        let unused = state.take_empty(self.shift)?;
        drop(state);
        if let Some(extent) = unused {
            // SAFETY: The spare was detached with zero live blocks.
            unsafe { source.release_extent(extent) };
        }
        Err(AllocError::exhausted())
    }

    pub(super) fn try_tail_resize(
        &self,
        frame: Frame<'_>,
        block: &LiveBlock,
        goal: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<Option<NonNull<u8>>, AllocError> {
        if frame.depth() != self.depth.get() {
            return Err(AllocError::would_block());
        }
        // Release is the only mutator permitted in a source callback. Drop
        // both borrows before any miss re-enters the *original* endpoint.
        let _gate = self
            .source
            .try_borrow_mut()
            .map_err(|_| AllocError::would_block())?;
        let new = goal.request();
        self.check_layout(new)?;
        if ranges
            .iter()
            .any(|r| r.len != 0 && r.source_offset != r.destination_offset)
        {
            // The disjoint helper will validate before allocating, even for
            // equal sizes. Individual memmoves cannot implement a swap.
            return Ok(None);
        }
        validate_resize_ranges(block, goal, ranges)?;
        self.state.borrow_mut().resize_tail(frame, block, new)
    }

    pub(super) fn release_block(&self, address: usize, request: AllocRequest, frame: Frame<'_>) {
        self.state
            .borrow_mut()
            .release(address, request, self.shift, frame);
    }

    pub(super) fn is_active(&self, depth: usize) -> bool {
        depth == self.depth.get()
    }

    pub(super) fn finish_scope(
        &self,
        mark: &Mark,
        depth: usize,
        can_rewind: bool,
        parent: Option<&Cell<bool>>,
    ) {
        if can_rewind {
            self.state.borrow_mut().rewind(mark);
        } else {
            self.state.borrow_mut().invalidate_candidate();
            #[cfg(feature = "diagnostic-events")]
            if self.blocked.get() == usize::MAX {
                self.blocked_overflow.set(true);
            }
            self.blocked.set(self.blocked.get().saturating_add(1));
            if let Some(parent) = parent {
                parent.set(true);
            }
        }
        self.depth.set(depth - 1);
    }

    fn check_layout(&self, request: AllocRequest) -> Result<(), AllocError> {
        if self.shift.is_some()
            && request.layout().size().max(request.layout().align()) > self.request.layout().size()
        {
            return Err(AllocError::unsupported_layout());
        }
        Ok(())
    }

    /// Requests backend reclamation independently of chunk trimming.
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

    /// Runs a bounded source maintenance step without returning any leases.
    pub fn try_purge_step(&mut self, limits: S::Limits) -> Result<S::Report, S::Error>
    where
        S: PurgeStep,
    {
        self.source
            .get_mut()
            .as_mut()
            .expect("source is present until consumption")
            .try_purge_step(limits)
    }

    /// Returns all leases and the source if there are no outstanding blocks.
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

impl<S: ExtentSource, P: TailPolicy, const N: usize> Drop for Arena<S, P, N> {
    fn drop(&mut self) {
        let _ = self.try_trim(usize::MAX);
    }
}

// SAFETY: Every range is derived from a stable lease, with checked bounds and
// a cursor above every live block. Only dead suffixes are reused (C1–C4,C11).
unsafe impl<S: ExtentSource, P: TailPolicy, const N: usize> Allocate for Arena<S, P, N> {
    #[inline(always)]
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let pointer = self.allocate(goal.request())?;
        // SAFETY: This lease is occupied through the exact new cursor, not the segment end.
        Ok(unsafe { LiveBlock::issue(pointer, goal, goal.request().layout().size()) })
    }

    #[inline(always)]
    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        _: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        // SAFETY: The caller supplies an empty slot, and Arena only grants
        // the exact request regardless of the validated ceiling.
        let pending = unsafe { slot.prepare(request, request.layout().size()) };
        let pointer = self.allocate(request)?;
        // SAFETY: The cursor and domain accounting now cover these exact bytes.
        unsafe { pending.publish(pointer) };
        Ok(())
    }
}

// SAFETY: C5 supplies a matching owner and request. Only a proven last
// allocation may retreat its cursor. Release never invokes the source (C6).
unsafe impl<S: ExtentSource, P: TailPolicy, const N: usize> Release for Arena<S, P, N> {
    #[inline(always)]
    unsafe fn release(&self, block: LiveBlock) {
        self.release_block(block.pointer().addr().get(), block.request(), Frame::root());
    }

    #[inline(always)]
    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        // SAFETY: The caller transfers this root's unique live owner. No
        // user callbacks or fallible operations are performed by retirement.
        unsafe {
            slot.retire_with(|pointer, request| {
                self.release_block(pointer.addr().get(), request, Frame::root());
            });
        }
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        if P::TRACK
            && let Some(resized) = self.try_tail_resize(Frame::root(), current, goal, ranges)?
        {
            // SAFETY: The tail check validated this generation and committed exactly the new cursor.
            *current = unsafe { LiveBlock::issue(resized, goal, goal.request().layout().size()) };
            return Ok(());
        }
        // SAFETY: The same unique owner and mappings are still unmodified.
        unsafe { replace_via_copy(self, current, goal, ranges) }
    }
}

// SAFETY: Only detached whole leases with no live derived block are returned.
// Active frame lifetimes prevent obtaining this exclusive reference (C9).
unsafe impl<S: ExtentSource, P: TailPolicy, const N: usize> Trim for Arena<S, P, N> {
    fn try_trim(&mut self, target: usize) -> Result<TrimReport, TrimError> {
        let mut report = TrimReport::default();
        while report.bytes_released() < target {
            let Some(source) = self.source.get_mut().as_mut() else {
                break;
            };
            let Some(extent) = self
                .state
                .get_mut()
                .take_empty(self.shift)
                .map_err(|e| TrimError::new(report, e))?
            else {
                break;
            };
            report = TrimReport::new(
                report.bytes_released() + extent.len(),
                report.blocks_released() + 1,
            );
            // SAFETY: The original source receives its exact detached lease.
            unsafe { source.release_extent(extent) };
        }
        Ok(report)
    }
}

impl<S: ExtentSource, P: TailPolicy, const N: usize> Inspect for Arena<S, P, N> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let Ok(state) = self.state.try_borrow() else {
            let _node =
                output.push_node("allocx-arena::Arena", None, parent, MemoryStats::default());
            #[cfg(feature = "inspect-ext")]
            if let Some(node) = _node {
                use super::support::diag::{BLOCKED, CAPACITY, DEAD, PADDING, REQUESTED, USED};
                use allocx_core::diagnostics::{Reading, Reason, Window};
                for def in [&USED, &CAPACITY, &BLOCKED, &REQUESTED] {
                    output.record(node, def, Reading::Unavailable(Reason::Busy), Window::Node);
                }
                for def in [&PADDING, &DEAD] {
                    if output.requested(def, true) {
                        output.record(node, def, Reading::Unavailable(Reason::Busy), Window::Node);
                    }
                }
            }
            return;
        };
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_blocks: Some(state.live_blocks()),
            retained_bytes: Some(state.retained_bytes()),
            ..MemoryStatsParts::default()
        });
        let _node = output.push_node("allocx-arena::Arena", None, parent, stats);
        #[cfg(feature = "inspect-ext")]
        if let Some(node) = _node
            && output.diagnostic_report().is_some()
        {
            use super::support::diag::BLOCKED;
            use allocx_core::diagnostics::{Reading, Window::Node};

            let v = self.blocked.get();
            #[cfg(feature = "diagnostic-events")]
            let blocked = if self.blocked_overflow.get() {
                Reading::Saturated
            } else {
                Reading::Exact(v)
            };
            #[cfg(not(feature = "diagnostic-events"))]
            let blocked = if v == usize::MAX {
                Reading::LowerBound(v)
            } else {
                Reading::Exact(v)
            };
            output.record(node, &BLOCKED, blocked, Node);
            state.inspect_detail(output, node);
        }
    }
}
