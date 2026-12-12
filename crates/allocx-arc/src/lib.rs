//! Atomic shared ownership for targets with pointer-width atomic operations.
//! The control block and its payload use the explicitly supplied allocator handle.
#![no_std]
#![cfg(target_has_atomic = "ptr")]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(test)]
extern crate std;

use core::{
    alloc::Layout,
    marker::PhantomData,
    mem::{ManuallyDrop, MaybeUninit},
    ops::Deref,
    ptr::{self, NonNull},
};

use allocx_core::{
    AllocRequest, Release, ReserveError, TryClone, TryDowngrade, TryNewIn, TryUpgrade,
};
pub use allocx_core::{
    BuildError as SharedAllocError, BuildParts as SharedAllocParts, RefCountError,
};

#[cfg(not(test))]
use core::sync::atomic::{AtomicUsize, Ordering, fence};

#[cfg(test)]
use loom::{
    model as loom_model,
    sync::{
        Arc as LoomArc,
        atomic::{AtomicUsize, Ordering, fence},
    },
    thread as loom_thread,
};

#[cfg(test)]
use std::{assert, assert_eq};

struct ControlBlock<T, A> {
    strong: AtomicUsize,
    weak: AtomicUsize,
    request: AllocRequest,
    allocator: ManuallyDrop<A>,
    payload: MaybeUninit<T>,
}

/// An atomic shared owner allocated in an explicit allocator domain.
pub struct Arc<T, A: Release> {
    pointer: NonNull<ControlBlock<T, A>>,
    marker: PhantomData<(*const (), ControlBlock<T, A>)>,
}

/// A non-owning handle that keeps an `Arc` control block alive.
pub struct Weak<T, A: Release> {
    pointer: NonNull<ControlBlock<T, A>>,
    marker: PhantomData<(*const (), ControlBlock<T, A>)>,
}

struct ImplicitWeakGuard<T, A: Release> {
    pointer: NonNull<ControlBlock<T, A>>,
    marker: PhantomData<ControlBlock<T, A>>,
}

/// # Safety
/// The control block must remain allocated for `'a`; the caller must keep access limited to this
/// atomic field so it cannot alias payload destruction.
unsafe fn strong_counter<'a, T, A>(pointer: NonNull<ControlBlock<T, A>>) -> &'a AtomicUsize {
    // SAFETY: The caller guarantees the allocation is live, and the raw projection references
    // only the strong counter rather than creating a shared reference to the payload.
    unsafe { &*ptr::addr_of!((*pointer.as_ptr()).strong) }
}

/// # Safety
/// The control block must remain allocated for `'a`; the caller must keep access limited to this
/// atomic field so it cannot alias payload destruction.
unsafe fn weak_counter<'a, T, A>(pointer: NonNull<ControlBlock<T, A>>) -> &'a AtomicUsize {
    // SAFETY: The caller guarantees the allocation is live, and the raw projection references
    // only the weak counter rather than creating a shared reference to the payload.
    unsafe { &*ptr::addr_of!((*pointer.as_ptr()).weak) }
}

impl<T, A: Release> TryNewIn<T, A> for Arc<T, A> {
    fn try_new_in(value: T, allocator: A) -> Result<Self, SharedAllocError<T, A>> {
        Self::try_new_in(value, allocator)
    }
}

impl<T, A: Release> TryClone for Arc<T, A> {
    type Error = RefCountError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        self.clone_handle()
    }
}

impl<T, A: Release> TryClone for Weak<T, A> {
    type Error = RefCountError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        self.clone_handle()
    }
}

impl<T, A: Release> TryDowngrade for Arc<T, A> {
    type Weak = Weak<T, A>;

    fn try_downgrade(&self) -> Result<Self::Weak, RefCountError> {
        self.acquire_weak()
    }
}

impl<T, A: Release> TryUpgrade for Weak<T, A> {
    type Strong = Arc<T, A>;

    fn try_upgrade(&self) -> Result<Option<Self::Strong>, RefCountError> {
        self.acquire_strong()
    }
}

impl<T, A: Release> Arc<T, A> {
    /// Allocates one control block and moves `value` into it.
    pub fn try_new_in(value: T, allocator: A) -> Result<Self, SharedAllocError<T, A>> {
        let request = match AllocRequest::try_new(Layout::new::<ControlBlock<T, A>>()) {
            Ok(request) => request,
            Err(_) => {
                return Err(SharedAllocError::new(
                    ReserveError::CapacityOverflow,
                    value,
                    allocator,
                ));
            }
        };
        let allocation = match allocator.try_allocate(request) {
            Ok(allocation) => allocation,
            Err(error) => {
                return Err(SharedAllocError::new(
                    ReserveError::Alloc(error),
                    value,
                    allocator,
                ));
            }
        };
        let pointer = allocation.cast::<ControlBlock<T, A>>();
        let control = ControlBlock {
            strong: AtomicUsize::new(1),
            weak: AtomicUsize::new(1),
            request,
            allocator: ManuallyDrop::new(allocator),
            payload: MaybeUninit::new(value),
        };
        // SAFETY: `try_allocate` returned a unique block with this exact layout and alignment;
        // writing the complete control block initializes its allocator, counters, and payload.
        unsafe { pointer.as_ptr().write(control) };
        Ok(Self {
            pointer,
            marker: PhantomData,
        })
    }

    /// Returns a shared reference to the payload.
    pub fn get(&self) -> &T {
        // SAFETY: Every `Arc` is a strong owner, so the payload remains initialized until this
        // handle is dropped; the field projection avoids borrowing the counters or allocator.
        let payload = unsafe { ptr::addr_of!((*self.pointer.as_ptr()).payload).cast::<T>() };
        // SAFETY: The strong owner keeps this initialized payload alive for the returned borrow.
        unsafe { &*payload }
    }

    /// Returns the number of live strong owners in this control block.
    pub fn strong_count(this: &Self) -> usize {
        // SAFETY: A live `Arc` keeps its control block allocated.
        unsafe { strong_counter(this.pointer).load(Ordering::Relaxed) }
    }

    /// Returns the number of explicit weak owners, excluding the implicit payload sentinel.
    pub fn weak_count(this: &Self) -> usize {
        // SAFETY: A live `Arc` keeps its control block allocated.
        let weak = unsafe { weak_counter(this.pointer).load(Ordering::Relaxed) };
        let strong = unsafe { strong_counter(this.pointer).load(Ordering::Relaxed) };
        if strong > 0 { weak - 1 } else { weak }
    }

    /// Increments the strong count without cloning the payload or allocator.
    pub fn try_clone(&self) -> Result<Self, RefCountError> {
        <Self as TryClone>::try_clone(self)
    }

    fn clone_handle(&self) -> Result<Self, RefCountError> {
        // SAFETY: `self` owns a strong count, so the control block is live and strong is nonzero.
        let strong = unsafe { strong_counter(self.pointer) };
        increment(
            strong,
            usize::MAX,
            Ordering::Relaxed,
            RefCountError::StrongCountOverflow,
        )?;
        Ok(Self {
            pointer: self.pointer,
            marker: PhantomData,
        })
    }

    /// Creates a weak handle without cloning the payload or allocator.
    pub fn try_downgrade(&self) -> Result<Weak<T, A>, RefCountError> {
        <Self as TryDowngrade>::try_downgrade(self)
    }

    fn acquire_weak(&self) -> Result<Weak<T, A>, RefCountError> {
        // SAFETY: `self` owns a strong count, so the control block is live.
        let weak = unsafe { weak_counter(self.pointer) };
        increment(
            weak,
            usize::MAX,
            Ordering::Relaxed,
            RefCountError::WeakCountOverflow,
        )?;
        Ok(Weak {
            pointer: self.pointer,
            marker: PhantomData,
        })
    }

    /// Takes the payload if this is the only strong owner, preserving this handle otherwise.
    pub fn try_unwrap(this: Self) -> Result<T, Self> {
        let control_pointer = this.pointer.as_ptr();
        let unwrapped = {
            // SAFETY: `this` owns a strong count and keeps the block live for this compare-exchange.
            let strong = unsafe { &(*control_pointer).strong };
            strong
                .compare_exchange(1, 0, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
        };
        if !unwrapped {
            return Err(this);
        }
        let this = ManuallyDrop::new(this);
        // SAFETY: The unique strong count was changed to zero, and the payload remains initialized.
        let value = unsafe { ptr::read(ptr::addr_of!((*control_pointer).payload).cast::<T>()) };
        // SAFETY: The sentinel is still one live weak count and this call consumes it exactly once.
        unsafe { release_weak(this.pointer) };
        Ok(value)
    }
}

impl<T, A: Release> Weak<T, A> {
    /// Returns the number of live strong owners, which may be zero.
    pub fn strong_count(&self) -> usize {
        // SAFETY: This `Weak` owns an explicit weak count and keeps the control block allocated.
        unsafe { strong_counter(self.pointer).load(Ordering::Relaxed) }
    }

    /// Returns the number of explicit weak owners in this control block.
    pub fn weak_count(&self) -> usize {
        // SAFETY: This `Weak` keeps the control block allocated.
        let weak = unsafe { weak_counter(self.pointer).load(Ordering::Relaxed) };
        let strong = unsafe { strong_counter(self.pointer).load(Ordering::Relaxed) };
        if strong > 0 { weak - 1 } else { weak }
    }

    /// Increments the weak count without cloning the payload or allocator.
    pub fn try_clone(&self) -> Result<Self, RefCountError> {
        <Self as TryClone>::try_clone(self)
    }

    fn clone_handle(&self) -> Result<Self, RefCountError> {
        // SAFETY: This `Weak` owns an explicit count, so the control block is live.
        let weak = unsafe { weak_counter(self.pointer) };
        increment(
            weak,
            usize::MAX,
            Ordering::Relaxed,
            RefCountError::WeakCountOverflow,
        )?;
        Ok(Self {
            pointer: self.pointer,
            marker: PhantomData,
        })
    }

    /// Creates a strong owner if the payload has not begun destruction.
    pub fn try_upgrade(&self) -> Result<Option<Arc<T, A>>, RefCountError> {
        <Self as TryUpgrade>::try_upgrade(self)
    }

    fn acquire_strong(&self) -> Result<Option<Arc<T, A>>, RefCountError> {
        // SAFETY: This `Weak` owns an explicit count, so the control block is live.
        let strong = unsafe { strong_counter(self.pointer) };
        if !increment_if_nonzero(
            strong,
            usize::MAX,
            Ordering::Acquire,
            RefCountError::StrongCountOverflow,
        )? {
            return Ok(None);
        }
        Ok(Some(Arc {
            pointer: self.pointer,
            marker: PhantomData,
        }))
    }
}

#[cfg(test)]
#[test]
fn increment_respects_an_injected_small_limit() {
    loom_model(|| {
        let counter = AtomicUsize::new(1);
        assert_eq!(
            increment(
                &counter,
                2,
                Ordering::Relaxed,
                RefCountError::WeakCountOverflow,
            ),
            Ok(())
        );
        assert_eq!(counter.load(Ordering::Relaxed), 2);
        assert_eq!(
            increment(
                &counter,
                2,
                Ordering::Relaxed,
                RefCountError::WeakCountOverflow,
            ),
            Err(RefCountError::WeakCountOverflow)
        );
        assert_eq!(counter.load(Ordering::Relaxed), 2);
    });
}

#[cfg(test)]
#[test]
fn upgrade_distinguishes_an_expired_count_from_an_injected_limit() {
    loom_model(|| {
        let expired = AtomicUsize::new(0);
        assert_eq!(
            increment_if_nonzero(
                &expired,
                2,
                Ordering::Acquire,
                RefCountError::StrongCountOverflow,
            ),
            Ok(false)
        );
        let full = AtomicUsize::new(2);
        assert_eq!(
            increment_if_nonzero(
                &full,
                2,
                Ordering::Acquire,
                RefCountError::StrongCountOverflow,
            ),
            Err(RefCountError::StrongCountOverflow)
        );
        assert_eq!(full.load(Ordering::Relaxed), 2);
    });
}

#[cfg(test)]
struct LifecycleModel {
    strong: AtomicUsize,
    weak: AtomicUsize,
    payload_drops: AtomicUsize,
    block_releases: AtomicUsize,
}

#[cfg(test)]
impl LifecycleModel {
    fn new() -> Self {
        Self {
            strong: AtomicUsize::new(1),
            weak: AtomicUsize::new(2),
            payload_drops: AtomicUsize::new(0),
            block_releases: AtomicUsize::new(0),
        }
    }

    fn drop_strong(&self) {
        if self.strong.fetch_sub(1, Ordering::Release) == 1 {
            fence(Ordering::Acquire);
            self.payload_drops.fetch_add(1, Ordering::Relaxed);
            self.drop_weak();
        }
    }

    fn drop_weak(&self) {
        if self.weak.fetch_sub(1, Ordering::Release) == 1 {
            fence(Ordering::Acquire);
            self.block_releases.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn try_upgrade(&self) -> bool {
        increment_if_nonzero(
            &self.strong,
            usize::MAX,
            Ordering::Acquire,
            RefCountError::StrongCountOverflow,
        )
        .is_ok_and(|incremented| incremented)
    }
}

#[cfg(test)]
struct BoundedCounterModel {
    strong: AtomicUsize,
    weak: AtomicUsize,
}

#[cfg(test)]
impl BoundedCounterModel {
    fn new() -> Self {
        Self {
            strong: AtomicUsize::new(1),
            weak: AtomicUsize::new(2),
        }
    }

    fn try_clone_strong(&self) -> bool {
        increment(
            &self.strong,
            2,
            Ordering::Relaxed,
            RefCountError::StrongCountOverflow,
        )
        .is_ok()
    }

    fn try_downgrade(&self) -> bool {
        increment(
            &self.weak,
            3,
            Ordering::Relaxed,
            RefCountError::WeakCountOverflow,
        )
        .is_ok()
    }

    fn try_clone_weak(&self) -> bool {
        increment(
            &self.weak,
            3,
            Ordering::Relaxed,
            RefCountError::WeakCountOverflow,
        )
        .is_ok()
    }

    fn try_upgrade(&self) -> bool {
        increment_if_nonzero(
            &self.strong,
            2,
            Ordering::Acquire,
            RefCountError::StrongCountOverflow,
        )
        .is_ok_and(|incremented| incremented)
    }

    fn release_temporary_strong(&self) {
        assert!(self.strong.fetch_sub(1, Ordering::Release) > 1);
    }

    fn release_temporary_weak(&self) {
        assert!(self.weak.fetch_sub(1, Ordering::Release) > 2);
    }
}

#[cfg(test)]
#[test]
fn loom_models_last_strong_drop_racing_with_weak_upgrade() {
    loom_model(|| {
        let state = LoomArc::new(LifecycleModel::new());
        let drop_state = LoomArc::clone(&state);
        let upgrade_state = LoomArc::clone(&state);
        let dropper = loom_thread::spawn(move || drop_state.drop_strong());
        let upgrader = loom_thread::spawn(move || {
            if upgrade_state.try_upgrade() {
                upgrade_state.drop_strong();
            }
        });

        assert!(dropper.join().is_ok());
        assert!(upgrader.join().is_ok());
        assert_eq!(state.strong.load(Ordering::Relaxed), 0);
        assert_eq!(state.payload_drops.load(Ordering::Relaxed), 1);
        assert_eq!(state.weak.load(Ordering::Relaxed), 1);
        assert_eq!(state.block_releases.load(Ordering::Relaxed), 0);

        state.drop_weak();
        assert_eq!(state.weak.load(Ordering::Relaxed), 0);
        assert_eq!(state.block_releases.load(Ordering::Relaxed), 1);
    });
}

#[cfg(test)]
#[test]
fn loom_models_bounded_clone_downgrade_and_upgrade_contention() {
    loom_model(|| {
        let state = LoomArc::new(BoundedCounterModel::new());
        let clone_state = LoomArc::clone(&state);
        let upgrade_state = LoomArc::clone(&state);
        let cloner = loom_thread::spawn(move || {
            if clone_state.try_clone_strong() {
                clone_state.release_temporary_strong();
            }
        });
        let upgrader = loom_thread::spawn(move || {
            if upgrade_state.try_upgrade() {
                upgrade_state.release_temporary_strong();
            }
        });

        assert!(cloner.join().is_ok());
        assert!(upgrader.join().is_ok());
        assert_eq!(state.strong.load(Ordering::Relaxed), 1);
    });

    loom_model(|| {
        let state = LoomArc::new(BoundedCounterModel::new());
        let downgrade_state = LoomArc::clone(&state);
        let weak_clone_state = LoomArc::clone(&state);
        let downgrader = loom_thread::spawn(move || {
            if downgrade_state.try_downgrade() {
                downgrade_state.release_temporary_weak();
            }
        });
        let weak_cloner = loom_thread::spawn(move || {
            if weak_clone_state.try_clone_weak() {
                weak_clone_state.release_temporary_weak();
            }
        });

        assert!(downgrader.join().is_ok());
        assert!(weak_cloner.join().is_ok());
        assert_eq!(state.weak.load(Ordering::Relaxed), 2);
    });
}

impl<T, A: Release> Drop for Arc<T, A> {
    fn drop(&mut self) {
        let control_pointer = self.pointer.as_ptr();
        let last = {
            // SAFETY: This handle owns one strong count and therefore keeps the block live.
            let strong = unsafe { &(*control_pointer).strong };
            strong.fetch_sub(1, Ordering::Release) == 1
        };
        if last {
            fence(Ordering::Acquire);
            let guard = ImplicitWeakGuard {
                pointer: self.pointer,
                marker: PhantomData,
            };
            // SAFETY: The count reached zero, so no strong handle can borrow the payload.
            // Acquire synchronization ensures prior strong-owner accesses happen before Drop.
            let payload = unsafe { ptr::addr_of_mut!((*control_pointer).payload).cast::<T>() };
            // SAFETY: The last strong owner exclusively owns this initialized payload slot.
            unsafe { ptr::drop_in_place(payload) };
            drop(guard);
        }
    }
}

impl<T, A: Release> Drop for Weak<T, A> {
    fn drop(&mut self) {
        // SAFETY: This handle owns one explicit weak count.
        unsafe { release_weak(self.pointer) };
    }
}

impl<T, A: Release> Drop for ImplicitWeakGuard<T, A> {
    fn drop(&mut self) {
        // SAFETY: The last strong owner created this guard for the one implicit sentinel.
        unsafe { release_weak(self.pointer) };
    }
}

impl<T, A: Release> Deref for Arc<T, A> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.get()
    }
}

fn increment(
    counter: &AtomicUsize,
    limit: usize,
    success: Ordering,
    error: RefCountError,
) -> Result<(), RefCountError> {
    let mut current = counter.load(Ordering::Relaxed);
    loop {
        if current >= limit {
            return Err(error);
        }
        let Some(next) = current.checked_add(1) else {
            return Err(error);
        };
        match counter.compare_exchange_weak(current, next, success, Ordering::Relaxed) {
            Ok(_) => return Ok(()),
            Err(observed) => current = observed,
        }
    }
}

fn increment_if_nonzero(
    counter: &AtomicUsize,
    limit: usize,
    success: Ordering,
    error: RefCountError,
) -> Result<bool, RefCountError> {
    let mut current = counter.load(Ordering::Relaxed);
    loop {
        if current == 0 {
            return Ok(false);
        }
        if current >= limit {
            return Err(error);
        }
        let Some(next) = current.checked_add(1) else {
            return Err(error);
        };
        match counter.compare_exchange_weak(current, next, success, Ordering::Relaxed) {
            Ok(_) => return Ok(true),
            Err(observed) => current = observed,
        }
    }
}

unsafe fn release_weak<T, A: Release>(pointer: NonNull<ControlBlock<T, A>>) {
    let last = {
        // SAFETY: The caller owns one weak count, and that count keeps this block allocated.
        let weak = unsafe { weak_counter(pointer) };
        weak.fetch_sub(1, Ordering::Release) == 1
    };
    if last {
        fence(Ordering::Acquire);
        // SAFETY: The counter reached zero, so no other handle can access the block or allocator.
        unsafe { free_control_block(pointer) };
    }
}

unsafe fn free_control_block<T, A: Release>(mut pointer: NonNull<ControlBlock<T, A>>) {
    let (request, allocator) = {
        // SAFETY: The caller established that the final weak count was consumed; no aliases remain.
        let control = unsafe { pointer.as_mut() };
        let request = control.request;
        // SAFETY: The allocator is initialized and is taken only on the unique final release path.
        let allocator = unsafe { ManuallyDrop::take(&mut control.allocator) };
        (request, allocator)
    };
    // SAFETY: The allocator and exact request are the pair that created this live control block.
    unsafe { allocator.release(pointer.cast(), request) };
    drop(allocator);
}

// SAFETY: Each strong owner is counted atomically. `T` can be moved to the thread that runs its
// final destructor, and `A` can be moved to the thread that releases the final weak block owner.
unsafe impl<T: Send + Sync, A: Release + Send> Send for Arc<T, A> {}

// SAFETY: Shared references expose only `&T`, whose access is synchronized by the caller's `T`;
// the allocator is not accessed through shared Arc references after construction.
unsafe impl<T: Send + Sync, A: Release + Send> Sync for Arc<T, A> {}

// SAFETY: A weak handle only accesses atomic counts and can move with the allocator's eventual
// release thread; payload access requires a successful strong upgrade with the same bounds.
unsafe impl<T: Send + Sync, A: Release + Send> Send for Weak<T, A> {}

// SAFETY: Weak operations use atomic counts only, while a payload reference can be obtained only
// by upgrading to an Arc whose Sync implementation requires `T: Send + Sync`.
unsafe impl<T: Send + Sync, A: Release + Send> Sync for Weak<T, A> {}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Clone for Arc<T, A> {
    fn clone(&self) -> Self {
        match <Self as TryClone>::try_clone(self) {
            Ok(clone) => clone,
            Err(_) => panic!("Arc strong count overflow"),
        }
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Arc<T, A> {
    /// Creates a weak handle, panicking only if the weak count is exhausted.
    pub fn downgrade(this: &Self) -> Weak<T, A> {
        match <Self as TryDowngrade>::try_downgrade(this) {
            Ok(weak) => weak,
            Err(_) => panic!("Arc weak count overflow"),
        }
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Clone for Weak<T, A> {
    fn clone(&self) -> Self {
        match <Self as TryClone>::try_clone(self) {
            Ok(clone) => clone,
            Err(_) => panic!("Arc weak count overflow"),
        }
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Weak<T, A> {
    /// Upgrades to a strong owner, panicking only if the strong count is exhausted.
    pub fn upgrade(&self) -> Option<Arc<T, A>> {
        match <Self as TryUpgrade>::try_upgrade(self) {
            Ok(owner) => owner,
            Err(_) => panic!("Arc strong count overflow"),
        }
    }
}
