use core::{
    cell::UnsafeCell,
    marker::PhantomData,
    ops::{Deref, DerefMut},
    ptr::NonNull,
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, InPlaceResize, Inspect, InspectNodeIndex, InspectOutput,
    MemoryStats, Release, ResizeRange, Trim, TrimError, TrimReport,
};
use allocx_lock::{FifoRawMutex, RawMutex};

enum RawLockRef<'a> {
    Lifo(&'a RawMutex),
    Fifo(&'a FifoRawMutex),
}

/// A blocking mutex that serializes access to an allocator handle using the LIFO `RawMutex`.
pub struct Mutex<A> {
    raw: RawMutex,
    inner: UnsafeCell<A>,
}

/// A blocking mutex that grants queued waiters access in FIFO order using `FifoRawMutex`.
pub struct FairMutex<A> {
    raw: FifoRawMutex,
    inner: UnsafeCell<A>,
}

/// An exclusive borrow of a value protected by [`Mutex`] or [`FairMutex`].
///
/// A guard cannot move to another thread. It is shareable only when the protected value is `Sync`.
pub struct MutexGuard<'a, A> {
    raw: RawLockRef<'a>,
    inner: &'a UnsafeCell<A>,
    _not_send: PhantomData<*mut ()>,
}

impl<'a, A> MutexGuard<'a, A> {
    fn new(raw: RawLockRef<'a>, inner: &'a UnsafeCell<A>) -> Self {
        Self {
            raw,
            inner,
            _not_send: PhantomData,
        }
    }
}

impl<A> Deref for MutexGuard<'_, A> {
    type Target = A;

    fn deref(&self) -> &Self::Target {
        // SAFETY: This guard owns the raw lock, excluding every other access to the inner value.
        unsafe { &*self.inner.get() }
    }
}

impl<A> DerefMut for MutexGuard<'_, A> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: The guard uniquely owns the raw lock for its entire lifetime.
        unsafe { &mut *self.inner.get() }
    }
}

impl<A> Drop for MutexGuard<'_, A> {
    fn drop(&mut self) {
        match self.raw {
            RawLockRef::Lifo(raw) => {
                // SAFETY: This guard corresponds to one successful acquisition and borrows the lock.
                unsafe { raw.unlock() };
            }
            RawLockRef::Fifo(raw) => {
                // SAFETY: This guard corresponds to one successful acquisition and borrows the lock.
                unsafe { raw.unlock() };
            }
        }
    }
}

// SAFETY: Sharing a guard exposes &A through Deref, safe across threads only when A: Sync.
unsafe impl<A: Sync> Sync for MutexGuard<'_, A> {}

impl<A> Mutex<A> {
    /// Creates an unlocked mutex without requiring `A: Sync`.
    pub const fn new(inner: A) -> Self {
        Self {
            raw: RawMutex::new(),
            inner: UnsafeCell::new(inner),
        }
    }

    /// Acquires the mutex, blocking until exclusive access is available.
    pub fn lock(&self) -> MutexGuard<'_, A> {
        // SAFETY: The returned guard borrows this mutex and releases this acquisition on drop.
        unsafe { self.raw.lock() };
        MutexGuard::new(RawLockRef::Lifo(&self.raw), &self.inner)
    }

    /// Attempts to acquire the mutex without blocking.
    pub fn try_lock(&self) -> Option<MutexGuard<'_, A>> {
        // SAFETY: A successful acquisition is paired with the returned guard's drop.
        if unsafe { self.raw.try_lock() } {
            Some(MutexGuard::new(RawLockRef::Lifo(&self.raw), &self.inner))
        } else {
            None
        }
    }

    /// Returns exclusive access to the inner value.
    pub fn get_mut(&mut self) -> &mut A {
        self.inner.get_mut()
    }

    /// Consumes the mutex and returns the inner value.
    pub fn into_inner(self) -> A {
        self.inner.into_inner()
    }
}

// SAFETY: The mutex moves its inner value together with the lock; sending it requires A: Send.
unsafe impl<A: Send> Send for Mutex<A> {}

// SAFETY: The raw lock serializes every shared access, and A may move between accessing threads.
unsafe impl<A: Send> Sync for Mutex<A> {}

// SAFETY: Every allocation request is serialized and delegated unchanged to the same inner domain.
unsafe impl<A: Allocate + Send> Allocate for Mutex<A> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.lock().try_allocate(request)
    }
}

// SAFETY: The exact pointer and request are forwarded while the inner allocator is exclusively held.
unsafe impl<A: Release + Send> Release for Mutex<A> {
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
unsafe impl<A: InPlaceResize + Send> InPlaceResize for Mutex<A> {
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

// SAFETY: Trim has exclusive wrapper access and forwards the maintenance request unchanged.
unsafe impl<A: Trim + Send> Trim for Mutex<A> {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        self.inner.get_mut().try_trim(target_bytes)
    }
}

impl<A: Inspect + Send> Inspect for Mutex<A> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        inspect_locked(self.lock(), output, parent, "allocx-sync::Mutex");
    }
}

impl<A> FairMutex<A> {
    /// Creates an unlocked FIFO mutex without requiring `A: Sync`.
    pub const fn new(inner: A) -> Self {
        Self {
            raw: FifoRawMutex::new(),
            inner: UnsafeCell::new(inner),
        }
    }

    /// Acquires the mutex, blocking until exclusive access is granted in FIFO order.
    pub fn lock(&self) -> MutexGuard<'_, A> {
        // SAFETY: The returned guard borrows this mutex and releases this acquisition on drop.
        unsafe { self.raw.lock() };
        MutexGuard::new(RawLockRef::Fifo(&self.raw), &self.inner)
    }

    /// Attempts to acquire the mutex without blocking.
    pub fn try_lock(&self) -> Option<MutexGuard<'_, A>> {
        // SAFETY: A successful acquisition is paired with the returned guard's drop.
        if unsafe { self.raw.try_lock() } {
            Some(MutexGuard::new(RawLockRef::Fifo(&self.raw), &self.inner))
        } else {
            None
        }
    }

    /// Returns exclusive access to the inner value.
    pub fn get_mut(&mut self) -> &mut A {
        self.inner.get_mut()
    }

    /// Consumes the mutex and returns the inner value.
    pub fn into_inner(self) -> A {
        self.inner.into_inner()
    }
}

// SAFETY: The mutex moves its inner value together with the lock; sending it requires A: Send.
unsafe impl<A: Send> Send for FairMutex<A> {}

// SAFETY: The FIFO raw lock serializes every shared access, and A may move between threads.
unsafe impl<A: Send> Sync for FairMutex<A> {}

// SAFETY: Every allocation request is serialized and delegated unchanged to the same inner domain.
unsafe impl<A: Allocate + Send> Allocate for FairMutex<A> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.lock().try_allocate(request)
    }
}

// SAFETY: The exact pointer and request are forwarded while the inner allocator is exclusively held.
unsafe impl<A: Release + Send> Release for FairMutex<A> {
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

// SAFETY: The same FIFO lock serializes in-place resize and preserves address guarantees.
unsafe impl<A: InPlaceResize + Send> InPlaceResize for FairMutex<A> {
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

// SAFETY: Trim has exclusive wrapper access and forwards the maintenance request unchanged.
unsafe impl<A: Trim + Send> Trim for FairMutex<A> {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        self.inner.get_mut().try_trim(target_bytes)
    }
}

impl<A: Inspect + Send> Inspect for FairMutex<A> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        inspect_locked(self.lock(), output, parent, "allocx-sync::FairMutex");
    }
}

fn inspect_locked<A: Inspect>(
    guard: MutexGuard<'_, A>,
    output: &mut InspectOutput<'_>,
    parent: Option<InspectNodeIndex>,
    component: &'static str,
) {
    let Some(node) = output.push_node(component, None, parent, MemoryStats::default()) else {
        return;
    };
    guard.inspect(output, Some(node));
}
