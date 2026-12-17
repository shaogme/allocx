use core::{
    cell::UnsafeCell,
    hint::spin_loop,
    num::NonZeroUsize,
    ops::{Deref, DerefMut},
    sync::atomic::{AtomicBool, Ordering},
};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, InPlaceResize, Inspect, InspectNodeIndex,
    InspectOutput, LiveBlock, LiveSlot, MemoryStats, Release, ResizeRange, Trim, TrimError,
    TrimReport,
};

#[cfg(all(feature = "inspect-ext", target_has_atomic = "ptr"))]
use allocx_core::diagnostics::{AtomicEvent, Reading, Window};

/// A non-fair, no-allocation spin mutex for a movable allocator handle.
pub struct SpinLock<A> {
    locked: AtomicBool,
    inner: UnsafeCell<A>,
}

struct SpinGuard<'a, A> {
    lock: &'a SpinLock<A>,
}

impl<A> SpinLock<A> {
    /// Creates an unlocked wrapper without requiring `A: Sync`.
    pub const fn new(inner: A) -> Self {
        Self {
            locked: AtomicBool::new(false),
            inner: UnsafeCell::new(inner),
        }
    }

    /// Blocks by spinning until exclusive access to the inner value is available.
    fn lock(&self) -> SpinGuard<'_, A> {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spin_loop();
        }
        SpinGuard { lock: self }
    }
}

impl<A> Deref for SpinGuard<'_, A> {
    type Target = A;

    fn deref(&self) -> &Self::Target {
        // SAFETY: This guard exists only while its lock flag is held, so no other guard can access A.
        unsafe { &*self.lock.inner.get() }
    }
}

impl<A> DerefMut for SpinGuard<'_, A> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: This guard uniquely owns the held lock for its entire lifetime.
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl<A> Drop for SpinGuard<'_, A> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
    }
}

// SAFETY: A moves together with the lock and is only accessed while the atomic lock is held.
unsafe impl<A: Send> Sync for SpinLock<A> {}

// SAFETY: The lock and its exclusively owned inner value may move together when A is Send.
unsafe impl<A: Send> Send for SpinLock<A> {}

// SAFETY: Every allocation request is serialized and delegated unchanged to the same inner domain.
unsafe impl<A: Allocate + Send> Allocate for SpinLock<A> {
    #[inline(always)]
    fn try_allocate(&self, request: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.lock().try_allocate(request)
    }

    #[inline(always)]
    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        ceiling: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        // SAFETY: The same vacant slot and goal are forwarded under the lock.
        unsafe { self.lock().try_allocate_into(request, ceiling, slot) }
    }
}

// SAFETY: The exact pointer and request are forwarded while exclusive access to A is held.
unsafe impl<A: Release + Send> Release for SpinLock<A> {
    #[inline(always)]
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: The caller's release preconditions apply unchanged to the locked inner allocator.
        unsafe { self.lock().release(current) };
    }

    #[inline(always)]
    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        // SAFETY: The same live record is retired under its issuing lock.
        unsafe { self.lock().release_from(slot) };
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        // SAFETY: The caller's owner and range preconditions are unchanged inside the same lock.
        unsafe { self.lock().try_resize(current, next, ranges) }
    }
}

// SAFETY: The same lock serializes in-place resize and preserves the inner address guarantees.
unsafe impl<A: InPlaceResize + Send> InPlaceResize for SpinLock<A> {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
    ) -> Result<(), AllocError> {
        // SAFETY: The caller's unique owner and exact request are forwarded unchanged.
        unsafe { self.lock().try_resize_in_place(current, next) }
    }
}

// SAFETY: Trim has exclusive access to the wrapper, so it can access the inner value without
// synchronization and preserves the inner partial-progress report unchanged.
unsafe impl<A: Trim + Send> Trim for SpinLock<A> {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        self.inner.get_mut().try_trim(target_bytes)
    }
}

impl<A: Inspect + Send> Inspect for SpinLock<A> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let guard = self.lock();
        let Some(node) = output.push_node(
            "allocx-sync::SpinLock",
            None,
            parent,
            MemoryStats::default(),
        ) else {
            return;
        };
        output.inspect_protected(&*guard, node);
    }
}

#[cfg(all(feature = "inspect-ext", target_has_atomic = "ptr"))]
mod metric_defs {
    use allocx_core::diagnostic_metrics;

    diagnostic_metrics! {"allocx-sync";
        LOCK:"lock_calls",Counter,Calls,Scalar,SinceInit;
        CONTENDED:"contended_calls",Counter,Calls,Scalar,SinceInit;
        HINTS:"spin_hints",Counter,Events,Scalar,SinceInit;
    }
}

#[cfg(all(feature = "inspect-ext", target_has_atomic = "ptr"))]
/// Per-instance counters for completed acquisitions, observed
/// contention, and actual spin hints. The counters are independent and
/// do not measure wall-clock wait time.
pub mod spin_diag {
    pub use super::metric_defs::{CONTENDED, HINTS, LOCK};
}

#[cfg(all(feature = "inspect-ext", target_has_atomic = "ptr"))]
/// Experimental, opt-in attempts and spin hints. No unprotected view
/// into the inner allocator is provided.
pub struct ProfiledSpinLock<A> {
    inner: SpinLock<A>,
    calls: AtomicEvent,
    contended: AtomicEvent,
    hints: AtomicEvent,
    overflow: AtomicBool,
}

#[cfg(all(feature = "inspect-ext", target_has_atomic = "ptr"))]
impl<A> ProfiledSpinLock<A> {
    /// Wraps an allocator in an initially unlocked spin lock with zero counters.
    pub const fn new(inner: A) -> Self {
        Self {
            inner: SpinLock::new(inner),
            calls: AtomicEvent::empty(),
            contended: AtomicEvent::empty(),
            hints: AtomicEvent::empty(),
            overflow: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> SpinGuard<'_, A> {
        let mut contended = false;
        let mut spins = 0usize;
        let mut overflow = false;
        while let Err(observed) = self.inner.locked.compare_exchange_weak(
            false,
            true,
            Ordering::Acquire,
            Ordering::Relaxed,
        ) {
            contended |= observed;
            overflow |= spins == usize::MAX;
            spins = spins.saturating_add(1);
            spin_loop();
        }
        let guard = SpinGuard { lock: &self.inner };
        self.calls.add(1);
        if contended {
            self.contended.add(1);
        }
        if spins != 0 {
            self.hints.add(spins);
        }
        if overflow {
            self.overflow.store(true, Ordering::Relaxed);
        }
        guard
    }
}

#[cfg(all(feature = "inspect-ext", target_has_atomic = "ptr"))]
// SAFETY: Every allocation request is serialized and delegated unchanged to the same inner domain.
unsafe impl<A: Allocate + Send> Allocate for ProfiledSpinLock<A> {
    #[inline(always)]
    fn try_allocate(&self, request: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.lock().try_allocate(request)
    }

    #[inline(always)]
    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        ceiling: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        // SAFETY: The same vacant slot and goal are forwarded under the lock.
        unsafe { self.lock().try_allocate_into(request, ceiling, slot) }
    }
}

#[cfg(all(feature = "inspect-ext", target_has_atomic = "ptr"))]
// SAFETY: The exact pointer and request are forwarded while exclusive access to A is held.
unsafe impl<A: Release + Send> Release for ProfiledSpinLock<A> {
    #[inline(always)]
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: The caller's release preconditions apply unchanged to the locked inner allocator.
        unsafe { self.lock().release(current) };
    }

    #[inline(always)]
    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        // SAFETY: The same live record is retired under its issuing lock.
        unsafe { self.lock().release_from(slot) };
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        // SAFETY: The caller's owner and range preconditions are unchanged inside the same lock.
        unsafe { self.lock().try_resize(current, next, ranges) }
    }
}

#[cfg(all(feature = "inspect-ext", target_has_atomic = "ptr"))]
// SAFETY: The same lock serializes in-place resize and preserves the inner address guarantees.
unsafe impl<A: InPlaceResize + Send> InPlaceResize for ProfiledSpinLock<A> {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
    ) -> Result<(), AllocError> {
        // SAFETY: The caller's unique owner and exact request are forwarded unchanged.
        unsafe { self.lock().try_resize_in_place(current, next) }
    }
}

#[cfg(all(feature = "inspect-ext", target_has_atomic = "ptr"))]
// SAFETY: Trim has exclusive access to the wrapper, so it can access the inner value without
// synchronization and preserves the inner partial-progress report unchanged.
unsafe impl<A: Trim + Send> Trim for ProfiledSpinLock<A> {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        self.inner.inner.get_mut().try_trim(target_bytes)
    }
}

#[cfg(all(feature = "inspect-ext", target_has_atomic = "ptr"))]
impl<A: Inspect + Send> Inspect for ProfiledSpinLock<A> {
    fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let guard = self.inner.lock();
        let Some(node) = out.push_node(
            "allocx-sync::ProfiledSpinLock",
            None,
            parent,
            MemoryStats::default(),
        ) else {
            return;
        };
        if out.wants_any(&[&spin_diag::LOCK, &spin_diag::CONTENDED, &spin_diag::HINTS]) {
            out.record(
                node,
                &spin_diag::LOCK,
                self.calls.read(),
                Window::Independent,
            );
            out.record(
                node,
                &spin_diag::CONTENDED,
                self.contended.read(),
                Window::Independent,
            );
            out.record(
                node,
                &spin_diag::HINTS,
                if self.overflow.load(Ordering::Relaxed) {
                    Reading::Saturated
                } else {
                    self.hints.read()
                },
                Window::Independent,
            );
        }
        out.inspect_protected(&*guard, node);
    }
}
