use core::{cell::Cell, num::NonZeroUsize, ptr::NonNull};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, LiveBlock, LiveSlot, Release, ResizeRange,
    replace_via_copy,
};
use allocx_source::ExtentSource;

use crate::{
    arena::Arena,
    policy::{Bump, Frame, Mark, TailPolicy},
    support::ScopeOutcome,
};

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

impl<'a, S: ExtentSource, P: TailPolicy, const N: usize> Scope<'a, S, P, N> {
    pub(super) fn new(
        arena: &'a Arena<S, P, N>,
        parent: Option<&'a Cell<bool>>,
        mark: Mark,
        depth: usize,
    ) -> Self {
        Self {
            arena,
            parent,
            mark,
            depth,
            live: Cell::new(0),
            blocked: Cell::new(false),
        }
    }

    fn frame(&self) -> Frame<'_> {
        Frame::scoped(self.depth, &self.mark)
    }

    #[inline]
    fn allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        if !self.arena.is_active(self.depth) {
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
        if !self.arena.is_active(self.depth) {
            return Err(AllocError::would_block());
        }
        self.arena.enter(Some(&self.blocked), f)
    }

    pub(super) fn can_rewind(&self) -> bool {
        self.arena.is_active(self.depth) && self.live.get() == 0 && !self.blocked.get()
    }
}

impl<S: ExtentSource, P: TailPolicy, const N: usize> Drop for Scope<'_, S, P, N> {
    fn drop(&mut self) {
        self.arena
            .finish_scope(&self.mark, self.depth, self.can_rewind(), self.parent);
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
