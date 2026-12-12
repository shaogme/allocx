use core::{
    marker::PhantomPinned,
    pin::pin,
    ptr::{addr_of, null_mut},
    sync::atomic::{AtomicPtr, Ordering},
};

use crate::raw_mutex_backend::{AtomicBackend, NativeBackend};

#[cfg(feature = "bench-instrumentation")]
use crate::raw_mutex_backend::BenchmarkCounters;

#[cfg(test)]
use loom::{
    model::Builder as LoomBuilder,
    sync::{
        Arc as LoomArc, Condvar as LoomCondvar, Mutex as LoomMutex,
        atomic::{
            AtomicPtr as LoomAtomicPtr, AtomicU32 as LoomAtomicU32, AtomicUsize as LoomAtomicUsize,
            Ordering as LoomOrdering,
        },
    },
    thread as loom_thread,
};

#[cfg(test)]
use std::{
    sync::{Arc, atomic::AtomicBool as StdAtomicBool, mpsc},
    thread,
    time::Duration,
};

const LOCKED: usize = 1;

#[repr(align(2))]
struct Waiter<B: AtomicBackend> {
    next: B::Pointer<Self>,
    park: B::Event,
    _pinned: PhantomPinned,
}

impl<B: AtomicBackend> Waiter<B> {
    fn new() -> Self {
        Self {
            next: B::pointer_new(null_mut()),
            park: B::event_new(0),
            _pinned: PhantomPinned,
        }
    }
}

struct LockState<B: AtomicBackend> {
    word: B::Pointer<Waiter<B>>,
}

impl<B: AtomicBackend> LockState<B> {
    unsafe fn lock(&self) {
        let mut observed = B::pointer_load(&self.word, Ordering::Acquire);
        loop {
            if !Self::is_locked(observed) {
                match B::pointer_compare_exchange_weak(
                    &self.word,
                    observed,
                    Self::set_locked(observed),
                    Ordering::Acquire,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => return,
                    Err(actual) => observed = actual,
                }
            } else {
                break;
            }
        }

        let waiter = pin!(Waiter::<B>::new());
        let waiter_ref = waiter.as_ref().get_ref();
        let waiter_pointer = addr_of!(*waiter_ref).cast_mut();

        loop {
            let state = B::pointer_load(&self.word, Ordering::Acquire);
            if !Self::is_locked(state) {
                if B::pointer_compare_exchange_weak(
                    &self.word,
                    state,
                    Self::set_locked(state),
                    Ordering::Acquire,
                    Ordering::Relaxed,
                )
                .is_ok()
                {
                    return;
                }
                continue;
            }

            B::pointer_store(
                &waiter_ref.next,
                Self::without_locked(state),
                Ordering::Relaxed,
            );
            if B::pointer_compare_exchange_weak(
                &self.word,
                state,
                Self::set_locked(waiter_pointer),
                Ordering::Release,
                Ordering::Relaxed,
            )
            .is_ok()
            {
                #[cfg(feature = "bench-instrumentation")]
                B::benchmark_queue_published();
                Self::arm_and_wait(&waiter_ref.park);
                B::event_store(&waiter_ref.park, 0, Ordering::Relaxed);
            }
        }
    }

    unsafe fn try_lock(&self) -> bool {
        let observed = B::pointer_load(&self.word, Ordering::Acquire);
        if Self::is_locked(observed) {
            return false;
        }
        B::pointer_compare_exchange(
            &self.word,
            observed,
            Self::set_locked(observed),
            Ordering::Acquire,
            Ordering::Relaxed,
        )
        .is_ok()
    }

    unsafe fn unlock(&self) {
        loop {
            let state = B::pointer_load(&self.word, Ordering::Acquire);
            let head = Self::without_locked(state);
            if head.is_null() {
                if B::pointer_compare_exchange_weak(
                    &self.word,
                    state,
                    head,
                    Ordering::Release,
                    Ordering::Relaxed,
                )
                .is_ok()
                {
                    return;
                }
                continue;
            }

            // SAFETY: The acquire load observed a published queue head. A waiter keeps its pinned
            // stack frame alive until it observes park = 3 after this unlock's final access.
            let next = unsafe { B::pointer_load(&(*head).next, Ordering::Relaxed) };
            if B::pointer_compare_exchange_weak(
                &self.word,
                state,
                next,
                Ordering::Release,
                Ordering::Relaxed,
            )
            .is_ok()
            {
                #[cfg(feature = "bench-instrumentation")]
                B::benchmark_queue_released();
                // SAFETY: The successful CAS removed this live waiter from the lock word; its
                // stack frame remains pinned through park = 3.
                let waiter = unsafe { &*head };
                Self::notify_waiter(&waiter.park);
                return;
            }
        }
    }

    fn is_locked(state: *mut Waiter<B>) -> bool {
        state.addr() & LOCKED != 0
    }

    fn set_locked(state: *mut Waiter<B>) -> *mut Waiter<B> {
        state.map_addr(|address| address | LOCKED)
    }

    fn without_locked(state: *mut Waiter<B>) -> *mut Waiter<B> {
        state.map_addr(|address| address & !LOCKED)
    }

    fn arm_and_wait(event: &B::Event) {
        match B::event_compare_exchange(event, 0, 1, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) | Err(2 | 3) => Self::wait_until_released(event),
            Err(_) => B::fatal(),
        }
    }

    fn notify_waiter(event: &B::Event) -> u32 {
        let previous = B::event_swap(event, 2, Ordering::AcqRel);
        match previous {
            0 => B::event_store(event, 3, Ordering::Release),
            1 => {
                B::wake(event);
                B::event_store(event, 3, Ordering::Release);
            }
            _ => B::fatal(),
        }
        previous
    }

    fn wait_until_released(event: &B::Event) {
        loop {
            match B::event_load(event, Ordering::Acquire) {
                1 => {
                    B::wait(event);
                }
                2 => B::spin_loop(),
                3 => return,
                _ => B::fatal(),
            }
        }
    }
}

/// An exclusive, non-recursive process-local mutex with a one-word lock state.
///
/// A contending call parks on a waiter event stored in that call's pinned stack
/// frame. Its event moves through unarmed, armed, wake-in-progress, and released
/// states; the waiter stays in its stack frame until it observes released. The
/// lock uses a LIFO queue, allows barging, and provides no owner-death guarantee.
/// It is not suitable for interrupt handlers, signal handlers, or async executors.
pub struct RawMutex {
    state: LockState<NativeBackend>,
}

impl RawMutex {
    /// Creates an unlocked mutex that can be used in static storage.
    pub const fn new() -> Self {
        Self {
            state: LockState {
                word: AtomicPtr::new(null_mut()),
            },
        }
    }

    /// Clears the counters shared by the raw-lock benchmarks.
    #[cfg(feature = "bench-instrumentation")]
    pub fn reset_benchmark_counters() {
        NativeBackend::reset_benchmark_counters();
    }

    /// Returns shared backend wait, wake, and waiter queue counters.
    #[cfg(feature = "bench-instrumentation")]
    pub fn benchmark_counters() -> BenchmarkCounters {
        NativeBackend::benchmark_counters()
    }

    /// Acquires the mutex, blocking until it becomes available.
    ///
    /// # Safety
    /// The mutex must remain alive and must not be recursively acquired. The
    /// thread must not be asynchronously cancelled or terminated while its
    /// waiter is queued or while it owns the lock. After this call returns, it
    /// must call `unlock` exactly once before cancellation or termination.
    pub unsafe fn lock(&self) {
        // SAFETY: The caller upholds the lock lifetime, non-recursion, and unlock pairing contract.
        unsafe { self.state.lock() };
    }

    /// Makes one non-blocking attempt to acquire the mutex.
    ///
    /// # Safety
    /// The mutex must remain alive, must not be recursively acquired, and any
    /// successful acquisition must be paired with one `unlock` by this thread
    /// before it is asynchronously cancelled or terminated.
    pub unsafe fn try_lock(&self) -> bool {
        // SAFETY: The caller upholds the lock lifetime, non-recursion, and unlock pairing contract.
        unsafe { self.state.try_lock() }
    }

    /// Releases the mutex and wakes at most one waiter.
    ///
    /// # Safety
    /// The caller must hold this mutex from a successful `lock` or `try_lock`
    /// call, and the mutex must remain alive until this call returns.
    pub unsafe fn unlock(&self) {
        // SAFETY: The caller owns the lock and keeps it alive through this release.
        unsafe { self.state.unlock() };
    }
}

impl Default for RawMutex {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
struct LoomBackend;

#[cfg(test)]
struct LoomEvent {
    state: LoomAtomicU32,
    wake_calls: LoomAtomicUsize,
    wake_active: LoomAtomicUsize,
    gate: LoomMutex<()>,
    condition: LoomCondvar,
}

#[cfg(test)]
impl AtomicBackend for LoomBackend {
    type Event = LoomEvent;
    type Word = LoomAtomicUsize;
    type Pointer<T: 'static> = LoomAtomicPtr<T>;

    fn word_load(word: &Self::Word, order: Ordering) -> usize {
        word.load(order)
    }

    fn word_store(word: &Self::Word, value: usize, order: Ordering) {
        word.store(value, order);
    }

    fn word_compare_exchange(
        word: &Self::Word,
        current: usize,
        new: usize,
        success: Ordering,
        failure: Ordering,
    ) -> Result<usize, usize> {
        word.compare_exchange(current, new, success, failure)
    }

    fn word_compare_exchange_weak(
        word: &Self::Word,
        current: usize,
        new: usize,
        success: Ordering,
        failure: Ordering,
    ) -> Result<usize, usize> {
        word.compare_exchange_weak(current, new, success, failure)
    }

    fn pointer_new<T: 'static>(value: *mut T) -> Self::Pointer<T> {
        LoomAtomicPtr::new(value)
    }

    fn pointer_load<T: 'static>(atomic: &Self::Pointer<T>, order: Ordering) -> *mut T {
        atomic.load(order)
    }

    fn pointer_store<T: 'static>(atomic: &Self::Pointer<T>, value: *mut T, order: Ordering) {
        atomic.store(value, order);
    }

    fn pointer_compare_exchange<T: 'static>(
        atomic: &Self::Pointer<T>,
        current: *mut T,
        new: *mut T,
        success: Ordering,
        failure: Ordering,
    ) -> Result<*mut T, *mut T> {
        atomic.compare_exchange(current, new, success, failure)
    }

    fn pointer_compare_exchange_weak<T: 'static>(
        atomic: &Self::Pointer<T>,
        current: *mut T,
        new: *mut T,
        success: Ordering,
        failure: Ordering,
    ) -> Result<*mut T, *mut T> {
        atomic.compare_exchange_weak(current, new, success, failure)
    }

    fn event_new(value: u32) -> Self::Event {
        LoomEvent {
            state: LoomAtomicU32::new(value),
            wake_calls: LoomAtomicUsize::new(0),
            wake_active: LoomAtomicUsize::new(0),
            gate: LoomMutex::new(()),
            condition: LoomCondvar::new(),
        }
    }

    fn event_load(event: &Self::Event, order: Ordering) -> u32 {
        event.state.load(order)
    }

    fn event_store(event: &Self::Event, value: u32, order: Ordering) {
        event.state.store(value, order);
    }

    fn event_compare_exchange(
        event: &Self::Event,
        current: u32,
        new: u32,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u32, u32> {
        event.state.compare_exchange(current, new, success, failure)
    }

    fn event_swap(event: &Self::Event, value: u32, order: Ordering) -> u32 {
        event.state.swap(value, order)
    }

    fn wait(event: &Self::Event) {
        let mut guard = match event.gate.lock() {
            Ok(guard) => guard,
            Err(_) => panic!("loom wait gate was poisoned"),
        };
        while event.state.load(LoomOrdering::Acquire) == 1 {
            guard = match event.condition.wait(guard) {
                Ok(guard) => guard,
                Err(_) => panic!("loom wait gate was poisoned"),
            };
        }
    }

    fn wake(event: &Self::Event) {
        event.wake_calls.fetch_add(1, LoomOrdering::Relaxed);
        event.wake_active.store(1, LoomOrdering::Relaxed);
        {
            let _guard = match event.gate.lock() {
                Ok(guard) => guard,
                Err(_) => panic!("loom wait gate was poisoned"),
            };
            event.condition.notify_one();
        }
        event.wake_active.store(0, LoomOrdering::Release);
    }

    fn spin_loop() {
        loom_thread::yield_now();
    }

    fn fatal() -> ! {
        panic!("loom mutex observed an invalid waiter event state")
    }
}

#[cfg(test)]
fn new_loom_state() -> LockState<LoomBackend> {
    LockState {
        word: LoomAtomicPtr::new(null_mut()),
    }
}

#[cfg(test)]
#[test]
fn tagged_pointer_helpers_preserve_waiter_provenance() {
    let waiter = pin!(Waiter::<NativeBackend>::new());
    let waiter_ref = waiter.as_ref().get_ref();
    let pointer = addr_of!(*waiter_ref).cast_mut();
    let tagged_pointer = LockState::<NativeBackend>::set_locked(pointer);

    assert!(LockState::<NativeBackend>::is_locked(tagged_pointer));
    let restored_pointer = LockState::<NativeBackend>::without_locked(tagged_pointer);
    assert_eq!(restored_pointer, pointer);
    // SAFETY: The address is restored from the tag on this live, pinned waiter pointer.
    let restored_waiter = unsafe { &*restored_pointer };
    assert!(NativeBackend::pointer_load(&restored_waiter.next, Ordering::Relaxed).is_null());
}

#[cfg(test)]
fn has_loom_waiter(state: &LockState<LoomBackend>) -> bool {
    let observed = LoomBackend::pointer_load(&state.word, LoomOrdering::Acquire);
    !LockState::<LoomBackend>::without_locked(observed).is_null()
}

#[cfg(test)]
fn check_loom_model(run: impl Fn() + Sync + Send + 'static) {
    let mut builder = LoomBuilder::new();
    builder.preemption_bound = Some(3);
    builder.check(run);
}

#[cfg(test)]
#[test]
fn loom_models_four_state_arming_and_wake_order() {
    check_loom_model(|| {
        let event = LoomArc::new(LoomBackend::event_new(0));
        let notified_from = LoomArc::new(LoomAtomicU32::new(u32::MAX));
        let waiter_event = LoomArc::clone(&event);
        let waiter = loom_thread::spawn(move || {
            LockState::<LoomBackend>::arm_and_wait(&waiter_event);
        });
        let notifier_event = LoomArc::clone(&event);
        let notifier_result = LoomArc::clone(&notified_from);
        let notifier = loom_thread::spawn(move || {
            let previous = LockState::<LoomBackend>::notify_waiter(&notifier_event);
            notifier_result.store(previous, LoomOrdering::Relaxed);
        });

        assert!(waiter.join().is_ok());
        assert!(notifier.join().is_ok());
        let previous = notified_from.load(LoomOrdering::Relaxed);
        assert!(previous == 0 || previous == 1);
        assert_eq!(event.state.load(LoomOrdering::Acquire), 3);
        assert_eq!(
            event.wake_calls.load(LoomOrdering::Relaxed),
            usize::from(previous == 1)
        );
        assert_eq!(event.wake_active.load(LoomOrdering::Acquire), 0);
    });
}

#[cfg(test)]
#[test]
fn loom_models_waiter_publication_and_wake_completion() {
    check_loom_model(|| {
        let state = LoomArc::new(new_loom_state());
        let active = LoomArc::new(LoomAtomicUsize::new(1));
        let completed = LoomArc::new(LoomAtomicUsize::new(0));
        // SAFETY: This model thread owns the newly acquired lock and releases it once below.
        unsafe { state.lock() };
        let waiter_state = LoomArc::clone(&state);
        let waiter_active = LoomArc::clone(&active);
        let waiter_completed = LoomArc::clone(&completed);
        let waiter = loom_thread::spawn(move || {
            // SAFETY: The spawned thread acquires and releases this live state exactly once.
            unsafe { waiter_state.lock() };
            assert_eq!(waiter_active.swap(1, LoomOrdering::Relaxed), 0);
            waiter_completed.fetch_add(1, LoomOrdering::Relaxed);
            waiter_active.store(0, LoomOrdering::Relaxed);
            // SAFETY: The spawned thread owns the lock acquired above.
            unsafe { waiter_state.unlock() };
        });

        while !has_loom_waiter(&state) {
            loom_thread::yield_now();
        }
        let contender_state = LoomArc::clone(&state);
        let contender = loom_thread::spawn(move || {
            // SAFETY: This thread does not own the lock and makes one non-recursive attempt.
            unsafe { contender_state.try_lock() }
        });
        let Ok(acquired) = contender.join() else {
            panic!("loom contender thread panicked");
        };
        assert!(!acquired);
        active.store(0, LoomOrdering::Relaxed);
        // SAFETY: The model thread still owns the lock acquired before spawning the waiter.
        unsafe { state.unlock() };

        assert!(waiter.join().is_ok());
        assert_eq!(completed.load(LoomOrdering::Relaxed), 1);
        assert_eq!(active.load(LoomOrdering::Relaxed), 0);
    });
}

#[cfg(test)]
#[test]
fn loom_models_barging_without_losing_queued_waiters() {
    let saw_barge = Arc::new(StdAtomicBool::new(false));
    let model_saw_barge = Arc::clone(&saw_barge);
    check_loom_model(move || {
        let state = LoomArc::new(new_loom_state());
        let completed = LoomArc::new(LoomAtomicUsize::new(0));
        // SAFETY: This model thread owns the newly acquired lock and releases it once below.
        unsafe { state.lock() };

        let waiter_state = LoomArc::clone(&state);
        let waiter_completed = LoomArc::clone(&completed);
        let waiter = loom_thread::spawn(move || {
            // SAFETY: This waiter acquires and releases the shared live state once.
            unsafe { waiter_state.lock() };
            waiter_completed.fetch_add(1, LoomOrdering::Relaxed);
            // SAFETY: This waiter owns the lock acquired above.
            unsafe { waiter_state.unlock() };
        });

        while !has_loom_waiter(&state) {
            loom_thread::yield_now();
        }
        // SAFETY: The model thread still owns the lock acquired before the waiter started.
        unsafe { state.unlock() };
        // SAFETY: The model thread has just released the lock and attempts a valid barging acquire.
        if unsafe { state.try_lock() } {
            model_saw_barge.store(true, Ordering::Relaxed);
            // SAFETY: The barging try_lock succeeded on this model thread.
            unsafe { state.unlock() };
        }

        assert!(waiter.join().is_ok());
        assert_eq!(completed.load(LoomOrdering::Relaxed), 1);
    });
    assert!(saw_barge.load(Ordering::Relaxed));
}

#[cfg(test)]
#[test]
fn native_backend_wait_handles_notification_before_and_during_sleep() {
    for notify_early in [false, true] {
        let event = Arc::new(NativeBackend::event_new(0));
        assert!(
            NativeBackend::event_compare_exchange(
                &event,
                0,
                1,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        );

        if notify_early {
            assert_eq!(LockState::<NativeBackend>::notify_waiter(&event), 1);
        }

        let waiter_event = Arc::clone(&event);
        let (ready, started) = mpsc::channel();
        let waiter = thread::spawn(move || {
            ready.send(()).expect("waiter reports its start");
            LockState::<NativeBackend>::wait_until_released(&waiter_event);
        });

        started.recv().expect("waiter reports its start");
        if !notify_early {
            thread::sleep(Duration::from_millis(10));
            assert_eq!(LockState::<NativeBackend>::notify_waiter(&event), 1);
        }
        waiter.join().expect("waiter observes final notification");
        assert_eq!(NativeBackend::event_load(&event, Ordering::Acquire), 3);
    }
}

#[cfg(test)]
#[test]
fn native_backend_wait_returns_when_event_is_no_longer_armed() {
    let event = NativeBackend::event_new(2);

    NativeBackend::wait(&event);

    assert_eq!(NativeBackend::event_load(&event, Ordering::Acquire), 2);
}

#[cfg(test)]
#[test]
fn unarmed_waiter_notification_skips_backend_wake() {
    let event = NativeBackend::event_new(0);

    assert_eq!(LockState::<NativeBackend>::notify_waiter(&event), 0);
    assert_eq!(NativeBackend::event_load(&event, Ordering::Acquire), 3);
}

#[cfg(test)]
mod tests {
    use core::{
        hint::spin_loop,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use std::{
        sync::{Arc, Barrier},
        thread,
        vec::Vec,
    };

    use super::RawMutex;

    #[test]
    fn raw_mutex_serializes_contending_threads_and_try_lock() {
        let lock = Arc::new(RawMutex::new());
        let counter = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicBool::new(false));
        let violated = Arc::new(AtomicBool::new(false));
        let start = Arc::new(Barrier::new(5));
        let workers = (0..4)
            .map(|_| {
                let lock = Arc::clone(&lock);
                let counter = Arc::clone(&counter);
                let active = Arc::clone(&active);
                let violated = Arc::clone(&violated);
                let start = Arc::clone(&start);
                thread::spawn(move || {
                    start.wait();
                    for _ in 0..1000 {
                        // SAFETY: This worker uses the same live lock and pairs this acquisition
                        // with one unlock on the same thread.
                        unsafe { lock.lock() };
                        if active.swap(true, Ordering::Relaxed) {
                            violated.store(true, Ordering::Relaxed);
                        }
                        counter.fetch_add(1, Ordering::Relaxed);
                        for _ in 0..32 {
                            spin_loop();
                        }
                        active.store(false, Ordering::Relaxed);
                        // SAFETY: This worker still owns the lock acquired above.
                        unsafe { lock.unlock() };
                    }
                })
            })
            .collect::<Vec<_>>();
        start.wait();
        for worker in workers {
            assert!(worker.join().is_ok());
        }

        assert!(!violated.load(Ordering::Relaxed));
        assert_eq!(counter.load(Ordering::Relaxed), 4000);
        // SAFETY: This is the main thread's one-shot attempt on a live mutex.
        assert!(unsafe { lock.try_lock() });
        // SAFETY: The preceding try_lock succeeded on this thread.
        unsafe { lock.unlock() };
    }
}
