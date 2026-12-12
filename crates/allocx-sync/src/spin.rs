use core::{
    cell::UnsafeCell,
    hint::spin_loop,
    ops::{Deref, DerefMut},
    ptr::NonNull,
    sync::atomic::{AtomicBool, Ordering},
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, InPlaceResize, Inspect, InspectNodeIndex, InspectOutput,
    MemoryStats, Release, ResizeRange, Trim, TrimError, TrimReport,
};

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
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.lock().try_allocate(request)
    }
}

// SAFETY: The exact pointer and request are forwarded while exclusive access to A is held.
unsafe impl<A: Release + Send> Release for SpinLock<A> {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller's release preconditions apply unchanged to the locked inner allocator.
        unsafe { self.lock().release(pointer, request) };
    }

    unsafe fn try_resize(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: The caller's owner and range preconditions are unchanged inside the same lock.
        unsafe { self.lock().try_resize(pointer, old, new, ranges) }
    }
}

// SAFETY: The same lock serializes in-place resize and preserves the inner address guarantees.
unsafe impl<A: InPlaceResize + Send> InPlaceResize for SpinLock<A> {
    unsafe fn try_resize_in_place(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<(), AllocError> {
        // SAFETY: The caller's unique owner and exact request are forwarded unchanged.
        unsafe { self.lock().try_resize_in_place(pointer, old, new) }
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
        guard.inspect(output, Some(node));
    }
}
