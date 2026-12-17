use core::{
    cell::UnsafeCell,
    marker::PhantomData,
    ops::{Deref, DerefMut},
    ptr::NonNull,
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, InPlaceResize, Inspect, InspectNodeIndex, InspectOutput,
    MemoryStats, Release, ResizeRange, Trim, TrimError, TrimReport,
    grant::{GrantEndpoint, GrantGoal, RawGrant},
};
use allocx_lock::{FifoRawMutex, RawMutex};

#[cfg(feature = "inspect-ext")]
use allocx_lock::{ProfiledFifoRawMutex, ProfiledRawMutex};

enum RawLockRef<'a> {
    Lifo(&'a RawMutex),
    Fifo(&'a FifoRawMutex),
    #[cfg(feature = "inspect-ext")]
    ProfiledLifo(&'a ProfiledRawMutex),
    #[cfg(feature = "inspect-ext")]
    ProfiledFifo(&'a ProfiledFifoRawMutex),
}

/// A blocking mutex that serializes access to a replaceable value using the LIFO `RawMutex`.
pub struct Mutex<A> {
    raw: RawMutex,
    inner: UnsafeCell<A>,
}

/// A blocking mutex that grants queued waiters access in FIFO order using `FifoRawMutex`.
pub struct FairMutex<A> {
    raw: FifoRawMutex,
    inner: UnsafeCell<A>,
}

/// A blocking, LIFO allocator adapter with a stable release endpoint.
///
/// Unlike [`Mutex`], it never lends out a mutable guard, even to a shared
/// alias of the wrapper. Allocation results remain live across lock calls.
pub struct AllocMutex<A> {
    lock: Mutex<A>,
}

/// A blocking FIFO allocator adapter with the same restrictions as [`AllocMutex`].
pub struct FairAllocMutex<A> {
    lock: FairMutex<A>,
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
            #[cfg(feature = "inspect-ext")]
            RawLockRef::ProfiledLifo(raw) => {
                // SAFETY: The matching guard owns this acquisition.
                unsafe {
                    raw.unlock();
                }
            }
            #[cfg(feature = "inspect-ext")]
            RawLockRef::ProfiledFifo(raw) => {
                // SAFETY: The matching guard owns this acquisition.
                unsafe {
                    raw.unlock();
                }
            }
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

macro_rules! allocator_lock {
    ($adapter:ident, $lock:ident) => {
        impl<A> $adapter<A> {
            /// Protects this allocator without requiring `A: Sync`.
            pub const fn new(inner: A) -> Self {
                Self {
                    lock: $lock::new(inner),
                }
            }
        }

        // SAFETY: The private lock is owned, never borrowed from an externally
        // accessible mutex. Neither a guard nor a replacement path escapes;
        // all requests are serialized on this one endpoint, even via aliases.
        unsafe impl<A: Allocate + Send> Allocate for $adapter<A> {
            fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
                self.lock.lock().try_allocate(request)
            }
        }

        // SAFETY: The exact pointer and request are forwarded while the inner allocator is exclusively held.
        unsafe impl<A: Release + Send> Release for $adapter<A> {
            unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
                // SAFETY: The caller's release preconditions apply unchanged to the locked inner allocator.
                unsafe { self.lock.lock().release(pointer, request) };
            }

            unsafe fn try_resize(
                &self,
                pointer: NonNull<u8>,
                old: AllocRequest,
                new: AllocRequest,
                ranges: &[ResizeRange],
            ) -> Result<NonNull<u8>, AllocError> {
                // SAFETY: The caller's owner and range preconditions are unchanged inside the same lock.
                unsafe { self.lock.lock().try_resize(pointer, old, new, ranges) }
            }
        }

        // SAFETY: No shared alias can replace this endpoint; the same lock covers
        // the complete transaction. Borrowed payloads never retain a lock guard.
        unsafe impl<A: GrantEndpoint + Send> GrantEndpoint for $adapter<A> {
            unsafe fn try_allocate_grant(&self, goal: GrantGoal) -> Result<RawGrant, AllocError> {
                // SAFETY: Unchanged request and ceiling, one protected domain.
                unsafe { self.lock.lock().try_allocate_grant(goal) }
            }

            unsafe fn release_grant(&self, current: RawGrant) {
                // SAFETY: Consume the complete record on the original domain.
                unsafe { self.lock.lock().release_grant(current) };
            }

            unsafe fn try_resize_grant(
                &self,
                current: &mut RawGrant,
                goal: GrantGoal,
                ranges: &[ResizeRange],
            ) -> Result<(), AllocError> {
                // SAFETY: Forward the unique record and all mappings atomically.
                unsafe { self.lock.lock().try_resize_grant(current, goal, ranges) }
            }
        }

        // SAFETY: The same lock serializes in-place resize and preserves the inner address guarantees.
        unsafe impl<A: InPlaceResize + Send> InPlaceResize for $adapter<A> {
            unsafe fn try_resize_in_place(
                &self,
                pointer: NonNull<u8>,
                old: AllocRequest,
                new: AllocRequest,
            ) -> Result<(), AllocError> {
                // SAFETY: The caller's unique owner and exact request are forwarded unchanged.
                unsafe { self.lock.lock().try_resize_in_place(pointer, old, new) }
            }
        }

        // SAFETY: Trim has exclusive wrapper access and forwards the maintenance request unchanged.
        unsafe impl<A: Trim + Send> Trim for $adapter<A> {
            fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
                self.lock.get_mut().try_trim(target_bytes)
            }
        }

        impl<A: Inspect + Send> Inspect for $adapter<A> {
            fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
                inspect_locked(
                    self.lock.quiet_lock(),
                    output,
                    parent,
                    concat!("allocx-sync::", stringify!($adapter)),
                    &self.lock,
                );
            }
        }
    };
}

allocator_lock!(AllocMutex, Mutex);
allocator_lock!(FairAllocMutex, FairMutex);

trait Observed {
    fn observe(&self, _: &mut InspectOutput<'_>, _: InspectNodeIndex) {}
}

impl<A> Observed for Mutex<A> {}

impl<A> Observed for FairMutex<A> {}

fn inspect_locked<A: Inspect>(
    guard: MutexGuard<'_, A>,
    output: &mut InspectOutput<'_>,
    parent: Option<InspectNodeIndex>,
    component: &'static str,
    lock: &impl Observed,
) {
    let Some(node) = output.push_node(component, None, parent, MemoryStats::default()) else {
        return;
    };
    lock.observe(output, node);
    output.inspect_protected(&*guard, node);
}

impl<A> Mutex<A> {
    fn quiet_lock(&self) -> MutexGuard<'_, A> {
        self.lock()
    }
}

impl<A> FairMutex<A> {
    fn quiet_lock(&self) -> MutexGuard<'_, A> {
        self.lock()
    }
}

#[cfg(feature = "inspect-ext")]
mod metric_defs {
    use allocx_core::diagnostic_metrics;

    diagnostic_metrics! {"allocx-lock";
        LOCK:"lock_calls",Counter,Calls,Scalar,SinceInit;
        CONTENDED:"contended_calls",Counter,Calls,Scalar,SinceInit;
        TRY:"try_calls",Counter,Calls,Scalar,SinceInit;
        FAILED:"try_failed",Counter,Calls,Scalar,SinceInit;
        ENQUEUE:"enqueue_events",Counter,Events,Scalar,SinceInit;
        PARK:"park_calls",Counter,Calls,Scalar,SinceInit;
        WAKE:"wake_calls",Counter,Calls,Scalar,SinceInit;
        GATE:"gate_spin_hints",Counter,Events,Scalar,SinceInit;
        SPIN:"wake_spin_hints",Counter,Events,Scalar,SinceInit;
    }
}

#[cfg(feature = "inspect-ext")]
/// Lifetime event descriptors for an individual profiled parking mutex.
/// OS wait/wake calls differ from enqueue or notification intent. Counters
/// are independently observed and may report sticky lower bounds.
pub mod diag {
    pub use super::metric_defs::{CONTENDED, ENQUEUE, FAILED, GATE, LOCK, PARK, SPIN, TRY, WAKE};
}

#[cfg(feature = "inspect-ext")]
enum View<'a> {
    Lifo(&'a ProfiledRawMutex),
    Fifo(&'a ProfiledFifoRawMutex),
}

#[cfg(feature = "inspect-ext")]
/// Observation-only independent reads. No payload lock, reset or parking.
pub struct LockView<'a>(View<'a>);

#[cfg(feature = "inspect-ext")]
impl<'a> From<&'a ProfiledRawMutex> for LockView<'a> {
    fn from(lock: &'a ProfiledRawMutex) -> Self {
        Self(View::Lifo(lock))
    }
}

#[cfg(feature = "inspect-ext")]
impl<'a> From<&'a ProfiledFifoRawMutex> for LockView<'a> {
    fn from(lock: &'a ProfiledFifoRawMutex) -> Self {
        Self(View::Fifo(lock))
    }
}

#[cfg(feature = "inspect-ext")]
impl Observed for LockView<'_> {
    fn observe(&self, out: &mut InspectOutput<'_>, node: InspectNodeIndex) {
        use allocx_core::diagnostics::{Reading, Reason, Window};
        use allocx_lock::LockCount;
        use diag::{CONTENDED, ENQUEUE, FAILED, GATE, LOCK, PARK, SPIN, TRY, WAKE};
        if !out.wants_any(&[
            &LOCK, &CONTENDED, &TRY, &FAILED, &ENQUEUE, &PARK, &WAKE, &GATE, &SPIN,
        ]) {
            return;
        }
        let s = match &self.0 {
            View::Lifo(lock) => lock.snapshot(),
            View::Fifo(lock) => lock.snapshot(),
        };
        for (def, count) in [
            (&LOCK, s.lock_calls),
            (&CONTENDED, s.contended_calls),
            (&TRY, s.try_calls),
            (&FAILED, s.try_failed),
            (&ENQUEUE, s.enqueue_events),
            (&PARK, s.park_calls),
            (&WAKE, s.wake_calls),
            (&GATE, s.gate_spin_hints),
            (&SPIN, s.wake_spin_hints),
        ] {
            let value = if def == &GATE && matches!(self.0, View::Lifo(_)) {
                Reading::Unavailable(Reason::NotApplicable)
            } else {
                match count {
                    LockCount::Exact(n) => Reading::Exact(n),
                    LockCount::LowerBound(n) => Reading::LowerBound(n),
                    LockCount::Saturated => Reading::Saturated,
                }
            };
            out.record(node, def, value, Window::Independent);
        }
    }
}

#[cfg(feature = "inspect-ext")]
impl Inspect for LockView<'_> {
    fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let name = match &self.0 {
            View::Lifo(_) => "allocx-lock::ProfiledRawMutex",
            View::Fifo(_) => "allocx-lock::ProfiledFifoRawMutex",
        };
        if let Some(node) = out.push_node(name, None, parent, MemoryStats::default()) {
            self.observe(out, node);
        }
    }
}
#[cfg(feature = "inspect-ext")]
macro_rules! metered {
    ($lock:ident,$adapter:ident,$raw:ident,$variant:ident,$plain:ident) => {
        /// Explicit per-instance event counters, separate from benchmark-only globals.
        pub struct $lock<A> {
            raw: $raw,
            inner: UnsafeCell<A>,
        }
        // SAFETY: Lock and payload travel together; the owning guard is not Send.
        unsafe impl<A: Send> Send for $lock<A> {}
        // SAFETY: All accesses are serialized by the same lock, even quiet captures.
        unsafe impl<A: Send> Sync for $lock<A> {}
        impl<A> $lock<A> {
            /// Wraps a payload in an initially unlocked mutex with zero counters.
            pub const fn new(inner: A) -> Self {
                Self {
                    raw: $raw::new(),
                    inner: UnsafeCell::new(inner),
                }
            }
            /// Acquires exclusive access to the payload and meters the call.
            pub fn lock(&self) -> MutexGuard<'_, A> {
                // SAFETY: The guard owns the lock until its Drop.
                unsafe {
                    self.raw.lock();
                }
                MutexGuard::new(RawLockRef::$variant(&self.raw), &self.inner)
            }
            /// Attempts acquisition without parking; a failed attempt is counted.
            pub fn try_lock(&self) -> Option<MutexGuard<'_, A>> {
                // SAFETY: Only successful acquisitions yield guards.
                if unsafe { self.raw.try_lock() } {
                    Some(MutexGuard::new(
                        RawLockRef::$variant(&self.raw),
                        &self.inner,
                    ))
                } else {
                    None
                }
            }
            fn quiet_lock(&self) -> MutexGuard<'_, A> {
                let raw = self.raw.unmetered();
                // SAFETY: The very same lock, paired with its unmetered release.
                unsafe {
                    raw.lock();
                }
                MutexGuard::new(RawLockRef::$plain(raw), &self.inner)
            }
            /// Returns an event-only view without locking the payload.
            pub fn view(&self) -> LockView<'_> {
                LockView(View::$plain(&self.raw))
            }
            /// Borrows the payload directly when exclusive access is already held.
            pub fn get_mut(&mut self) -> &mut A {
                self.inner.get_mut()
            }
            /// Consumes the mutex and returns the payload, discarding counters.
            pub fn into_inner(self) -> A {
                self.inner.into_inner()
            }
        }
        impl<A> Observed for $lock<A> {
            fn observe(&self, out: &mut InspectOutput<'_>, node: InspectNodeIndex) {
                self.view().observe(out, node);
            }
        }
        /// Allocator-only adapter. Inspection does not add a business acquisition.
        pub struct $adapter<A> {
            lock: $lock<A>,
        }
        impl<A> $adapter<A> {
            /// Returns an event-only view without locking the payload.
            pub fn view(&self) -> LockView<'_> {
                self.lock.view()
            }
        }
        allocator_lock!($adapter, $lock);
    };
}
#[cfg(feature = "inspect-ext")]
metered!(
    ProfiledMutex,
    ProfiledAllocMutex,
    ProfiledRawMutex,
    ProfiledLifo,
    Lifo
);
#[cfg(feature = "inspect-ext")]
metered!(
    ProfiledFairMutex,
    ProfiledFairAllocMutex,
    ProfiledFifoRawMutex,
    ProfiledFifo,
    Fifo
);
