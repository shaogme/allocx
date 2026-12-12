//! A bounded, segmented bump allocator with checked, nested scope rollback.
//! Individual blocks can be released logically; reset requires that no blocks remain live.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{
    alloc::Layout,
    cell::{Cell, RefCell},
    ptr::NonNull,
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
    MemoryStatsParts, Release, Trim, TrimError, TrimReport,
};
use allocx_index::{Queues, Radix};
use allocx_source::{Extent, ExtentSource, ReclaimFree, SourceError, SourceOutcome};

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
        match self.error {
            SourceError::Exhausted => AllocError::exhausted(),
            SourceError::Unsupported => AllocError::unsupported_layout(),
            SourceError::Backend { domain, code } => AllocError::backend(domain, code),
            _ => AllocError::corrupt_state(),
        }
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
    extent: Extent,
    capacity: usize,
    cursor: usize,
    live: usize,
}

impl Chunk {
    fn fit(&self, request: AllocRequest) -> Option<(NonNull<u8>, usize)> {
        // SAFETY: cursor stays within or one past the lease. Alignment is
        // computed from the real address, including unaligned caller slices.
        let current = unsafe { self.extent.base().add(self.cursor) };
        let padding = current.as_ptr().align_offset(request.layout().align());
        let offset = self.cursor.checked_add(padding)?;
        let end = offset.checked_add(request.layout().size())?;
        if end > self.capacity {
            return None;
        }
        // SAFETY: nonzero size and checked end prove the start is in range.
        Some((unsafe { self.extent.base().add(offset) }, end))
    }
}

struct Mark {
    top: Option<usize>,
    cursor: usize,
    used: usize,
}

struct State<const N: usize> {
    chunks: [Option<Chunk>; N],
    index: Radix<N>,
    stack: Queues<N, 1>,
    empty: Queues<N, 2>,
    used: usize,
    capacity: usize,
    retained: usize,
    live: usize,
}

impl<const N: usize> State<N> {
    fn empty() -> Self {
        Self {
            chunks: [const { None }; N],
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

    fn allocate(&mut self, request: AllocRequest, recycle: bool) -> Option<NonNull<u8>> {
        let top = self.stack.front(0);
        let candidate = top.and_then(|i| self.chunks[i].as_ref()?.fit(request).map(|fit| (i, fit)));
        let (i, (pointer, end)) = if let Some(found) = candidate {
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
            let saved = chunk.cursor;
            chunk.cursor = 0;
            let Some(fit) = chunk.fit(request) else {
                chunk.cursor = saved;
                return None;
            };
            self.used -= saved;
            self.stack.push(0, i);
            (i, fit)
        };
        let chunk = self.chunks[i].as_mut()?;
        self.empty.detach(i);
        // Each allocation consumes at least one byte. All sums and counts
        // are bounded by the checked sum of retained lease lengths.
        self.used += end - chunk.cursor;
        chunk.cursor = end;
        chunk.live += 1;
        self.live += 1;
        Some(pointer)
    }

    fn release(&mut self, key: usize) {
        let Some(i) = self.index.find(key) else {
            return;
        };
        let Some(chunk) = self.chunks[i].as_mut() else {
            return;
        };
        if chunk.live == 0 {
            return;
        }
        chunk.live -= 1;
        self.live -= 1;
        if chunk.live == 0 {
            self.empty.push(EMPTY, i);
        }
    }

    fn mark(&self) -> Mark {
        let top = self.stack.front(0);
        let cursor = top
            .and_then(|i| self.chunks[i].as_ref())
            .map_or(0, |c| c.cursor);
        Mark {
            top,
            cursor,
            used: self.used,
        }
    }

    fn rewind(&mut self, mark: &Mark) {
        // Active scopes cannot trim, reset or recycle anything on the stack.
        // Earlier frames can release blocks, so never restore old live counts.
        while let Some(i) = self.stack.front(0) {
            let Some(chunk) = self.chunks[i].as_mut() else {
                return;
            };
            if Some(i) == mark.top {
                chunk.cursor = mark.cursor;
                break;
            }
            if chunk.live != 0 {
                return;
            }
            chunk.cursor = 0;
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
        if chunk.live != 0 || self.index.find(key) != Some(i) {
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
pub struct Arena<S: ExtentSource, const N: usize = 1> {
    source: RefCell<Option<S>>,
    request: AllocRequest,
    shift: Option<u32>,
    state: RefCell<State<N>>,
    depth: Cell<usize>,
    blocked: Cell<usize>,
}

/// A borrowed allocation domain for one stack frame. Its owner and checkpoint
/// are private. Returning raw pointers is possible, but unpaired allocations
/// block rollback instead of being silently reused.
pub struct Scope<'a, S: ExtentSource, const N: usize = 1> {
    arena: &'a Arena<S, N>,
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

impl<S: ExtentSource> Arena<S> {
    /// Acquires a single extent, using all bytes actually granted by the source.
    pub fn try_new_in(source: S, request: AllocRequest) -> Result<Self, ArenaInitError<S>> {
        Self::init(source, request, None)
    }
}

impl<S: ExtentSource, const N: usize> Arena<S, N> {
    /// Uses one initial chunk and grows up to N. Each managed chunk is
    /// 2^chunk_order bytes with matching alignment, independent of lease tails.
    pub fn try_chunked_in(source: S, chunk_order: u32) -> Result<Self, ArenaInitError<S>> {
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
        })
    }

    /// Returns the inline bookkeeping layout, excluding the source handle.
    pub const fn metadata_layout() -> Layout {
        Layout::new::<State<N>>()
    }

    /// Managed capacity across all chunks (excluding unused oversized tails).
    pub fn capacity(&self) -> usize {
        self.state.borrow().capacity
    }

    /// Sum of active bump cursors, including padding but not abandoned tails.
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
        f: impl for<'s> FnOnce(&'s Scope<'_, S, N>) -> R,
    ) -> Result<ScopeOutcome<R>, AllocError> {
        self.enter(None, f)
    }

    fn enter<R>(
        &self,
        parent: Option<&Cell<bool>>,
        f: impl for<'s> FnOnce(&'s Scope<'_, S, N>) -> R,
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
            mark: self.state.borrow().mark(),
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

    fn allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        if self.shift.is_some()
            && request.layout().size().max(request.layout().align()) > self.request.layout().size()
        {
            return Err(AllocError::unsupported_layout());
        }
        let mut source = self
            .source
            .try_borrow_mut()
            .map_err(|_| AllocError::would_block())?;
        let recycle = self.depth.get() == 0 && self.shift.is_some();
        if let Some(block) = self.state.borrow_mut().allocate(request, recycle) {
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
        if let Some(block) = state.allocate(request, recycle) {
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
        if let Some(block) = state.allocate(request, recycle) {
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

    fn release_block(&self, pointer: NonNull<u8>) {
        let key = self.shift.map_or(0, |k| pointer.addr().get() >> k);
        self.state.borrow_mut().release(key);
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

impl<S: ExtentSource, const N: usize> Scope<'_, S, N> {
    /// Borrows a child frame. Suspended parents can still free existing blocks
    /// but cannot allocate or create siblings until this callback exits.
    pub fn try_scope<R>(
        &self,
        f: impl for<'s> FnOnce(&'s Scope<'_, S, N>) -> R,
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

impl<S: ExtentSource, const N: usize> Drop for Scope<'_, S, N> {
    fn drop(&mut self) {
        if self.can_rewind() {
            self.arena.state.borrow_mut().rewind(&self.mark);
        } else {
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
unsafe impl<S: ExtentSource, const N: usize> Allocate for Scope<'_, S, N> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        if self.depth != self.arena.depth.get() {
            return Err(AllocError::would_block());
        }
        let pointer = self.arena.allocate(request)?;
        self.live.set(self.live.get() + 1);
        Ok(pointer)
    }
}

// SAFETY: The caller returns a unique block to the same frame (C5–C6).
unsafe impl<S: ExtentSource, const N: usize> Release for Scope<'_, S, N> {
    unsafe fn release(&self, pointer: NonNull<u8>, _request: AllocRequest) {
        self.arena.release_block(pointer);
        self.live.set(self.live.get() - 1);
    }
}

impl<S: ExtentSource, const N: usize> Drop for Arena<S, N> {
    fn drop(&mut self) {
        let _ = self.try_trim(usize::MAX);
    }
}

// SAFETY: Every range is derived from a stable lease, with checked bounds and
// unique monotonically advanced cursors until an exclusive rewind (C1–C4,C11).
unsafe impl<S: ExtentSource, const N: usize> Allocate for Arena<S, N> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.allocate(request)
    }
}

// SAFETY: C5 supplies a matching owner and request. No release rewinds a
// cursor or invokes the source (C6).
unsafe impl<S: ExtentSource, const N: usize> Release for Arena<S, N> {
    unsafe fn release(&self, pointer: NonNull<u8>, _request: AllocRequest) {
        self.release_block(pointer);
    }
}

// SAFETY: Only detached whole leases with no live derived block are returned.
// Active frame lifetimes prevent obtaining this exclusive reference (C9).
unsafe impl<S: ExtentSource, const N: usize> Trim for Arena<S, N> {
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

impl<S: ExtentSource, const N: usize> Inspect for Arena<S, N> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_blocks: Some(self.live_blocks()),
            retained_bytes: Some(self.state.borrow().retained),
            ..MemoryStatsParts::default()
        });
        output.push_node("allocx-arena::Arena", None, parent, stats);
    }
}
