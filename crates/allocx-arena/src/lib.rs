//! A bounded, segmented bump allocator with checked, nested scope rollback.
//!
//! Choose [`Bump`] for logical release only, [`TailResize`] for continuous
//! growth or [`TailReclaim`] to additionally reuse the latest block on release.
//! Only a single candidate is remembered, never restored across a scope
//! boundary. A missed resize uses a disjoint replacement, not an error retry.
//! Reset requires that no blocks remain live, including forgotten owners.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

mod policy;

pub use policy::{Bump, TailPolicy, TailReclaim, TailResize};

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
use allocx_index::{Queues, Radix};
use allocx_source::{Extent, ExtentSource, PurgeStep, ReclaimFree, SourceError, SourceOutcome};

use policy::{Candidate, Frame, Mark, Slot};

/// An error returned while creating an arena, preserving the source for another attempt.
pub struct ArenaInitError<S> {
    source: S,
    error: SourceError,
}

impl<S> ArenaInitError<S> {
    /// Returns the fixed-size cause of initialization failure.
    pub const fn error(&self) -> SourceError {
        self.error
    }

    /// Maps the source failure to the allocation error used by Core capabilities.
    pub const fn alloc_error(&self) -> AllocError {
        self.error.alloc_error()
    }

    /// Returns the source owner so the caller can retry or choose another strategy.
    pub fn into_source(self) -> S {
        self.source
    }
}

/// Why an arena cannot be reset yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ArenaResetError {
    /// At least one allocated block still has a live logical owner.
    OutstandingAllocations,
}

const SPARE: usize = 0;
const EMPTY: usize = 1;

struct Chunk {
    #[cfg(feature = "diagnostic-events")]
    padding: Option<usize>,
    extent: Extent,
    capacity: usize,
    cursor: usize,
    live: usize,
}

impl Chunk {
    fn fit(&self, cursor: usize, request: AllocRequest) -> Option<(NonNull<u8>, usize)> {
        // SAFETY: cursor stays within or one past the lease. Alignment is
        // computed from the real address, including unaligned caller slices.
        let current = unsafe { self.extent.base().add(cursor) };
        let padding = current.as_ptr().align_offset(request.layout().align());
        let offset = cursor.checked_add(padding)?;
        let end = offset.checked_add(request.layout().size())?;
        if end > self.capacity {
            return None;
        }
        // SAFETY: nonzero size and checked end prove the start is in range.
        Some((unsafe { self.extent.base().add(offset) }, end))
    }
}

struct State<P: TailPolicy, const N: usize> {
    tail: P::Storage,
    chunks: [Option<Chunk>; N],
    #[cfg(feature = "diagnostic-events")]
    requests: Option<usize>,
    index: Radix<N>,
    stack: Queues<N, 1>,
    empty: Queues<N, 2>,
    used: usize,
    capacity: usize,
    retained: usize,
    live: usize,
}

impl<P: TailPolicy, const N: usize> State<P, N> {
    fn empty() -> Self {
        Self {
            tail: P::Storage::default(),
            chunks: [const { None }; N],
            #[cfg(feature = "diagnostic-events")]
            requests: Some(0),
            index: Radix::empty(),
            stack: Queues::empty(),
            empty: Queues::empty(),
            used: 0,
            capacity: 0,
            retained: 0,
            live: 0,
        }
    }

    fn publish(&mut self, extent: Extent, shift: Option<u32>) -> Result<(), Extent> {
        let capacity = shift.map_or(extent.len(), |k| 1usize << k);
        let key = shift.map_or(0, |k| extent.base().addr().get() >> k);
        if capacity > extent.len()
            || shift.is_some() && !extent.base().addr().get().is_multiple_of(capacity)
        {
            return Err(extent);
        }
        let Some(retained) = self.retained.checked_add(extent.len()) else {
            return Err(extent);
        };
        let Some(i) = self.index.insert(key) else {
            return Err(extent);
        };
        self.chunks[i] = Some(Chunk {
            #[cfg(feature = "diagnostic-events")]
            padding: Some(0),
            extent,
            capacity,
            cursor: 0,
            live: 0,
        });
        self.capacity += capacity;
        self.retained = retained;
        self.empty.push(SPARE, i);
        Ok(())
    }

    fn allocate(
        &mut self,
        request: AllocRequest,
        recycle: bool,
        depth: usize,
    ) -> Option<NonNull<u8>> {
        let top = self.stack.front(0).and_then(|i| {
            let chunk = self.chunks[i].as_ref()?;
            chunk.fit(chunk.cursor, request).map(|fit| (i, fit))
        });
        let (i, (pointer, end)) = if let Some(found) = top {
            found
        } else {
            let i = self.empty.front(SPARE).or_else(|| {
                if recycle {
                    self.empty.front(EMPTY)
                } else {
                    None
                }
            })?;
            let chunk = self.chunks[i].as_mut()?;
            let fit = chunk.fit(0, request)?;
            self.used -= chunk.cursor;
            chunk.cursor = 0;
            #[cfg(feature = "diagnostic-events")]
            {
                chunk.padding = Some(0);
            }
            self.stack.push(0, i);
            (i, fit)
        };
        let chunk = self.chunks[i].as_mut()?;
        self.empty.detach(i);
        // Each allocation consumes at least one byte. All sums and counts
        // are bounded by the checked sum of retained lease lengths.
        self.tail.set(Some(Candidate {
            slot: i,
            depth,
            before: chunk.cursor,
            start: end - request.layout().size(),
            request,
        }));
        #[cfg(feature = "diagnostic-events")]
        {
            let n = request.layout().size();
            self.requests = self.requests.and_then(|v| v.checked_add(n));
            chunk.padding = chunk
                .padding
                .and_then(|v| v.checked_add(end - n - chunk.cursor));
        }
        self.used += end - chunk.cursor;
        chunk.cursor = end;
        chunk.live += 1;
        self.live += 1;
        Some(pointer)
    }

    // C5 supplies ownership. Equality here is only an eligibility check.
    // No scope can reorder the stack or recycle an old empty chunk. Because
    // entry and exit invalidate the candidate, a different top from the
    // entry mark must have been pushed in this frame.
    #[inline]
    fn matching_tail(
        &self,
        frame: Frame<'_>,
        address: usize,
        request: AllocRequest,
    ) -> Result<Option<Candidate>, AllocError> {
        let Some(tail) = self.tail.get() else {
            return Ok(None);
        };
        if tail.depth != frame.depth() || tail.request != request {
            return Ok(None);
        }
        let chunk = self.chunks[tail.slot]
            .as_ref()
            .ok_or(AllocError::corrupt_state())?;
        if chunk.extent.base().addr().get().checked_add(tail.start) != Some(address) {
            return Ok(None);
        }
        if self.stack.front(0) != Some(tail.slot)
            || tail.before < frame.floor(tail.slot)
            || tail.before > tail.start
            || tail.start.checked_add(tail.request.layout().size()) != Some(chunk.cursor)
            || chunk.cursor > chunk.capacity
            || chunk.live == 0
            || self.used < chunk.cursor
        {
            return Err(AllocError::corrupt_state());
        }
        Ok(Some(tail))
    }

    fn resize_tail(
        &mut self,
        frame: Frame<'_>,
        block: &LiveBlock,
        new: AllocRequest,
    ) -> Result<Option<NonNull<u8>>, AllocError> {
        let address = block.pointer().addr().get();
        let old = block.request();
        let Some(tail) = self.matching_tail(frame, address, old)? else {
            return Ok(None);
        };
        let chunk = self.chunks[tail.slot]
            .as_mut()
            .ok_or(AllocError::corrupt_state())?;
        let Some(end) = tail.start.checked_add(new.layout().size()) else {
            return Ok(None);
        };
        if end > chunk.capacity || !address.is_multiple_of(new.layout().align()) {
            return Ok(None);
        }
        let used = self
            .used
            .checked_sub(chunk.cursor)
            .and_then(|rest| rest.checked_add(end))
            .ok_or(AllocError::corrupt_state())?;
        // SAFETY: Derive the whole new allocation from the retained lease,
        // not from a possible reborrow covering only the old range. The
        // same-offset mappings remain in place without reading padding (C8).
        let pointer = unsafe { chunk.extent.base().add(tail.start) };
        self.tail.set(Some(Candidate {
            request: new,
            ..tail
        }));
        #[cfg(feature = "diagnostic-events")]
        {
            self.requests = self
                .requests
                .and_then(|v| v.checked_sub(old.layout().size()))
                .and_then(|v| v.checked_add(new.layout().size()));
        }
        chunk.cursor = end;
        self.used = used;
        Ok(Some(pointer))
    }

    fn release(
        &mut self,
        address: usize,
        request: AllocRequest,
        shift: Option<u32>,
        frame: Frame<'_>,
    ) {
        let key = shift.map_or(0, |k| address >> k);
        let Some(i) = self.index.find(key) else {
            return;
        };
        if let Ok(Some(tail)) = self.matching_tail(frame, address, request)
            && tail.slot == i
        {
            self.tail.set(None);
            if P::RECLAIM
                && let Some(chunk) = self.chunks[i].as_mut()
            {
                self.used -= chunk.cursor - tail.before;
                #[cfg(feature = "diagnostic-events")]
                {
                    chunk.padding = chunk
                        .padding
                        .and_then(|p| p.checked_sub(tail.start - tail.before));
                }
                chunk.cursor = tail.before;
            }
        }
        let Some(chunk) = self.chunks[i].as_mut() else {
            return;
        };
        if chunk.live == 0 {
            return;
        }
        #[cfg(feature = "diagnostic-events")]
        {
            self.requests = self
                .requests
                .and_then(|v| v.checked_sub(request.layout().size()));
        }
        chunk.live -= 1;
        self.live -= 1;
        if chunk.live == 0 {
            self.empty.push(EMPTY, i);
        }
    }

    fn mark(&mut self) -> Mark {
        self.tail.set(None);
        let top = self.stack.front(0);
        let cursor = top
            .and_then(|i| self.chunks[i].as_ref())
            .map_or(0, |c| c.cursor);
        Mark {
            #[cfg(feature = "diagnostic-events")]
            padding: top
                .and_then(|i| self.chunks[i].as_ref())
                .map_or(Some(0), |c| c.padding),
            top,
            cursor,
            used: self.used,
        }
    }

    fn rewind(&mut self, mark: &Mark) {
        self.tail.set(None);
        // Active scopes cannot trim, reset or recycle anything on the stack.
        // Earlier frames can release blocks, so never restore old live counts.
        while let Some(i) = self.stack.front(0) {
            let Some(chunk) = self.chunks[i].as_mut() else {
                return;
            };
            if Some(i) == mark.top {
                chunk.cursor = mark.cursor;
                #[cfg(feature = "diagnostic-events")]
                {
                    chunk.padding = mark.padding;
                }
                break;
            }
            if chunk.live != 0 {
                return;
            }
            chunk.cursor = 0;
            #[cfg(feature = "diagnostic-events")]
            {
                chunk.padding = Some(0);
            }
            self.stack.detach(i);
            self.empty.push(SPARE, i);
        }
        self.used = mark.used;
    }

    fn take_empty(&mut self, shift: Option<u32>) -> Result<Option<Extent>, AllocError> {
        let Some(i) = self.empty.front(SPARE).or_else(|| self.empty.front(EMPTY)) else {
            return Ok(None);
        };
        let chunk = self.chunks[i].as_ref().ok_or(AllocError::corrupt_state())?;
        let key = shift.map_or(0, |k| chunk.extent.base().addr().get() >> k);
        if chunk.live != 0
            || self.index.find(key) != Some(i)
            || self.tail.get().is_some_and(|tail| tail.slot == i)
        {
            return Err(AllocError::corrupt_state());
        }
        self.used -= chunk.cursor;
        self.capacity -= chunk.capacity;
        self.retained -= chunk.extent.len();
        self.stack.detach(i);
        self.empty.detach(i);
        self.index.remove(key);
        Ok(self.chunks[i].take().map(|c| c.extent))
    }
}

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

/// A borrowed allocation domain for one stack frame. Its owner and checkpoint
/// are private. Returning raw pointers is possible, but unpaired allocations
/// block rollback instead of being silently reused.
pub struct Scope<'a, S: ExtentSource, P: TailPolicy = Bump, const N: usize = 1> {
    arena: &'a Arena<S, P, N>,
    parent: Option<&'a Cell<bool>>,
    mark: Mark,
    depth: usize,
    live: Cell<usize>,
    blocked: Cell<bool>,
}

/// Whether a callback's allocations could be completely rewound. Both outcomes
/// preserve its return value. An outstanding child also blocks all ancestors.
#[derive(Debug, Eq, PartialEq)]
#[must_use]
pub enum ScopeOutcome<R> {
    /// All blocks from the frame were released; its storage is reusable.
    Rewound(R),
    /// A forgotten owner or raw allocation kept storage live.
    OutstandingAllocations(R),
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
            return Err(ArenaInitError {
                source,
                error: SourceError::Unsupported,
            });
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
            Err(error) => return Err(ArenaInitError { source, error }),
        };
        let mut state = State::empty();
        if let Err(extent) = state.publish(extent, shift) {
            // SAFETY: No block was derived before the lease was rejected.
            unsafe { source.release_extent(extent) };
            return Err(ArenaInitError {
                source,
                error: SourceError::Unsupported,
            });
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
        self.state.borrow().capacity
    }

    /// Sum of cursors, including padding and non-reusable holes, but not unused suffixes.
    pub fn used(&self) -> usize {
        self.state.borrow().used
    }

    /// Number of outstanding logical byte blocks across all domains.
    pub fn live_blocks(&self) -> usize {
        self.state.borrow().live
    }

    /// Number of active and spare leases.
    pub fn chunk_count(&self) -> usize {
        self.state.borrow().index.count()
    }

    /// Counts frames for which rollback was blocked, even during unwinding.
    pub fn blocked_scopes(&self) -> usize {
        self.blocked.get()
    }

    /// Rewinds all chunks without calling user destructors or returning leases.
    pub fn try_reset(&mut self) -> Result<(), ArenaResetError> {
        let state = self.state.get_mut();
        if state.live != 0 {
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

    fn enter<R>(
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
        let frame = Scope {
            arena: self,
            parent,
            mark: self.state.borrow_mut().mark(),
            depth,
            live: Cell::new(0),
            blocked: Cell::new(false),
        };
        self.depth.set(depth);
        let value = f(&frame);
        if frame.can_rewind() {
            Ok(ScopeOutcome::Rewound(value))
        } else {
            Ok(ScopeOutcome::OutstandingAllocations(value))
        }
    }

    fn check_layout(&self, request: AllocRequest) -> Result<(), AllocError> {
        if self.shift.is_some()
            && request.layout().size().max(request.layout().align()) > self.request.layout().size()
        {
            return Err(AllocError::unsupported_layout());
        }
        Ok(())
    }

    #[inline(never)]
    fn allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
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

    fn try_tail_resize(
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

    fn release_block(&self, address: usize, request: AllocRequest, frame: Frame<'_>) {
        self.state
            .borrow_mut()
            .release(address, request, self.shift, frame);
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

impl<S: ExtentSource, P: TailPolicy, const N: usize> Scope<'_, S, P, N> {
    fn frame(&self) -> Frame<'_> {
        Frame::scoped(self.depth, &self.mark)
    }

    #[inline]
    fn allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        if self.depth != self.arena.depth.get() {
            return Err(AllocError::would_block());
        }
        let pointer = self.arena.allocate(request)?;
        self.live.set(self.live.get() + 1);
        Ok(pointer)
    }

    #[inline]
    fn release_block(&self, pointer: NonNull<u8>, request: AllocRequest) {
        self.arena
            .release_block(pointer.addr().get(), request, self.frame());
        self.live.set(self.live.get() - 1);
    }

    /// Borrows a child frame. Suspended parents can still free existing blocks
    /// but cannot allocate or create siblings until this callback exits.
    pub fn try_scope<R>(
        &self,
        f: impl for<'s> FnOnce(&'s Scope<'_, S, P, N>) -> R,
    ) -> Result<ScopeOutcome<R>, AllocError> {
        if self.depth != self.arena.depth.get() {
            return Err(AllocError::would_block());
        }
        self.arena.enter(Some(&self.blocked), f)
    }

    fn can_rewind(&self) -> bool {
        self.depth == self.arena.depth.get() && self.live.get() == 0 && !self.blocked.get()
    }
}

impl<S: ExtentSource, P: TailPolicy, const N: usize> Drop for Scope<'_, S, P, N> {
    fn drop(&mut self) {
        if self.can_rewind() {
            self.arena.state.borrow_mut().rewind(&self.mark);
        } else {
            self.arena.state.borrow_mut().tail.set(None);
            #[cfg(feature = "diagnostic-events")]
            if self.arena.blocked.get() == usize::MAX {
                self.arena.blocked_overflow.set(true);
            }
            self.arena
                .blocked
                .set(self.arena.blocked.get().saturating_add(1));
            if let Some(parent) = self.parent {
                parent.set(true);
            }
        }
        self.arena.depth.set(self.depth - 1);
    }
}

// SAFETY: Each frame has its own logical domain. Only its stack-top lifetime
// can advance the arena; the per-frame count protects forgotten owners (C2–C4).
unsafe impl<S: ExtentSource, P: TailPolicy, const N: usize> Allocate for Scope<'_, S, P, N> {
    #[inline(always)]
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let pointer = self.allocate(goal.request())?;
        // SAFETY: The cursor and frame count exclude exactly the requested bytes.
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

// SAFETY: The caller returns a unique block to the same frame (C5–C6).
unsafe impl<S: ExtentSource, P: TailPolicy, const N: usize> Release for Scope<'_, S, P, N> {
    #[inline(always)]
    unsafe fn release(&self, block: LiveBlock) {
        self.release_block(block.pointer(), block.request());
    }

    #[inline(always)]
    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        // SAFETY: The caller transfers the unique owner issued by this frame,
        // and release_block updates the very same frame's live count.
        unsafe { slot.retire_with(|pointer, request| self.release_block(pointer, request)) };
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        if P::TRACK
            && let Some(resized) =
                self.arena
                    .try_tail_resize(self.frame(), current, goal, ranges)?
        {
            // SAFETY: The tail check validated this generation and committed exactly the new cursor.
            *current = unsafe { LiveBlock::issue(resized, goal, goal.request().layout().size()) };
            return Ok(());
        }
        // SAFETY: The same unique owner and mappings are still unmodified.
        unsafe { replace_via_copy(self, current, goal, ranges) }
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
                use allocx_core::diagnostics::{Reading, Reason, Window};
                use diag::{BLOCKED, CAPACITY, DEAD, PADDING, REQUESTED, USED};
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
            live_blocks: Some(state.live),
            retained_bytes: Some(state.retained),
            ..MemoryStatsParts::default()
        });
        let _node = output.push_node("allocx-arena::Arena", None, parent, stats);
        #[cfg(feature = "inspect-ext")]
        if let Some(node) = _node
            && output.diagnostic_report().is_some()
        {
            use allocx_core::diagnostics::{Reading, Window::Node};
            use diag::{BLOCKED, CAPACITY, DEAD, PADDING, REQUESTED, USED};

            #[cfg(not(feature = "diagnostic-events"))]
            use allocx_core::diagnostics::Reason;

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
            output.record(node, &USED, Reading::Exact(state.used), Node);
            output.record(node, &CAPACITY, Reading::Exact(state.capacity), Node);
            #[cfg(feature = "diagnostic-events")]
            {
                use allocx_core::diagnostics::Cost;
                output.record(node, &REQUESTED, Reading::checked(state.requests), Node);
                let mut total = None;
                for def in [&PADDING, &DEAD] {
                    if let Some(batch) = output.prepare(
                        node,
                        def,
                        1,
                        Cost::Scan(if total.is_some() { 0 } else { N }),
                    ) {
                        let padding = *total.get_or_insert_with(|| {
                            state
                                .chunks
                                .iter()
                                .flatten()
                                .try_fold(0usize, |s, c| s.checked_add(c.padding?))
                        });
                        let result = if def == &PADDING {
                            padding
                        } else {
                            padding.and_then(|p| {
                                state.used.checked_sub(p)?.checked_sub(state.requests?)
                            })
                        };
                        batch.scalar(Reading::checked(result), Node);
                    }
                }
            }
            #[cfg(not(feature = "diagnostic-events"))]
            for def in [&PADDING, &DEAD, &REQUESTED] {
                if output.requested(def, def != &REQUESTED) {
                    output.record(node, def, Reading::Unavailable(Reason::Disabled), Node);
                }
            }
        }
    }
}

#[cfg(feature = "inspect-ext")]
mod metric_defs {
    use allocx_core::diagnostic_metrics;

    diagnostic_metrics! {"allocx-arena";
        USED:"used_bytes",Gauge,Bytes,Scalar,Current;
        CAPACITY:"capacity_bytes",Gauge,Bytes,Scalar,Current;
        BLOCKED:"blocked_scopes",Counter,Events,Scalar,SinceInit;
        REQUESTED:"live_request_bytes",Gauge,Bytes,Scalar,Current;
        PADDING:"padding_bytes",Gauge,Bytes,Scalar,Current;
        DEAD:"dead_bytes",Gauge,Bytes,Scalar,Current;
    }
}

#[cfg(feature = "inspect-ext")]
/// Arena gauges and, with `diagnostic-events`, its accumulated scope events.
/// `USED` includes requested live bytes, padding, and dead bytes below active
/// cursors; it is not total retained backing capacity. Padding and dead bytes
/// share a selected scan of the segment directory.
pub mod diag {
    pub use super::metric_defs::{BLOCKED, CAPACITY, DEAD, PADDING, REQUESTED, USED};
}
