use core::{
    marker::PhantomPinned,
    pin::pin,
    ptr::{addr_of, null_mut},
    sync::atomic::{AtomicPtr, AtomicUsize, Ordering},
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
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

const LOCKED: usize = 1;
const QUEUE_GATE: usize = 2;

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
    word: B::Word,
    head: B::Pointer<Waiter<B>>,
    tail: B::Pointer<Waiter<B>>,
    #[cfg(test)]
    queue_depth: B::Word,
}

impl<B: AtomicBackend> LockState<B> {
    unsafe fn lock(&self) {
        if B::word_compare_exchange(&self.word, 0, LOCKED, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            return;
        }

        let waiter = pin!(Waiter::<B>::new());
        let waiter_ref = waiter.as_ref().get_ref();
        let waiter_pointer = addr_of!(*waiter_ref).cast_mut();

        let state = self.acquire_queue_gate();
        if state & LOCKED == 0 {
            if !B::pointer_load(&self.head, Ordering::Relaxed).is_null() {
                B::fatal();
            }
            self.release_queue_gate(true);
            return;
        }

        self.enqueue(waiter_pointer);
        #[cfg(test)]
        self.increment_test_queue_depth();
        #[cfg(feature = "bench-instrumentation")]
        B::benchmark_queue_published();
        self.release_queue_gate(true);
        Self::arm_and_wait(&waiter_ref.park);
    }

    unsafe fn try_lock(&self) -> bool {
        B::word_compare_exchange(&self.word, 0, LOCKED, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    unsafe fn unlock(&self) {
        let state = self.acquire_queue_gate();
        if state & LOCKED == 0 {
            B::fatal();
        }

        let head = B::pointer_load(&self.head, Ordering::Relaxed);
        if head.is_null() {
            if !B::pointer_load(&self.tail, Ordering::Relaxed).is_null() {
                B::fatal();
            }
            self.release_queue_gate(false);
            return;
        }

        let tail = B::pointer_load(&self.tail, Ordering::Relaxed);
        if tail.is_null() {
            B::fatal();
        }

        // SAFETY: The queue gate protects the live pinned head and its next link. A waiter keeps
        // its stack frame alive until it observes park = 3 after unlock's final event access.
        let next = unsafe { B::pointer_load(&(*head).next, Ordering::Relaxed) };
        if head == tail && !next.is_null() || head != tail && next.is_null() {
            B::fatal();
        }
        B::pointer_store(&self.head, next, Ordering::Relaxed);
        if next.is_null() {
            B::pointer_store(&self.tail, null_mut(), Ordering::Relaxed);
        }
        #[cfg(test)]
        self.decrement_test_queue_depth();
        #[cfg(feature = "bench-instrumentation")]
        B::benchmark_queue_released();
        self.release_queue_gate(true);

        // SAFETY: The gate-protected removal detached this live pinned waiter, which remains in
        // its stack frame until notification publishes park = 3.
        let waiter = unsafe { &*head };
        Self::notify_waiter(&waiter.park);
    }

    fn enqueue(&self, waiter: *mut Waiter<B>) {
        let head = B::pointer_load(&self.head, Ordering::Relaxed);
        let tail = B::pointer_load(&self.tail, Ordering::Relaxed);
        if head.is_null() != tail.is_null() {
            B::fatal();
        }
        if tail.is_null() {
            B::pointer_store(&self.head, waiter, Ordering::Relaxed);
        } else {
            // SAFETY: The tail pointer belongs to a pinned, live waiter in the gated queue.
            unsafe {
                if !B::pointer_load(&(*tail).next, Ordering::Relaxed).is_null() {
                    B::fatal();
                }
                B::pointer_store(&(*tail).next, waiter, Ordering::Relaxed);
            }
        }
        B::pointer_store(&self.tail, waiter, Ordering::Relaxed);
    }

    fn acquire_queue_gate(&self) -> usize {
        loop {
            let state = B::word_load(&self.word, Ordering::Acquire);
            if state & QUEUE_GATE == 0
                && B::word_compare_exchange_weak(
                    &self.word,
                    state,
                    state | QUEUE_GATE,
                    Ordering::Acquire,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                return state | QUEUE_GATE;
            }
            B::spin_loop();
        }
    }

    fn release_queue_gate(&self, locked: bool) {
        B::word_store(&self.word, usize::from(locked), Ordering::Release);
    }

    #[cfg(test)]
    fn increment_test_queue_depth(&self) {
        let depth = B::word_load(&self.queue_depth, Ordering::Relaxed);
        B::word_store(&self.queue_depth, depth + 1, Ordering::Relaxed);
    }

    #[cfg(test)]
    fn decrement_test_queue_depth(&self) {
        let depth = B::word_load(&self.queue_depth, Ordering::Relaxed);
        if depth == 0 {
            B::fatal();
        }
        B::word_store(&self.queue_depth, depth - 1, Ordering::Relaxed);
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

/// An exclusive, non-recursive process-local FIFO mutex.
///
/// A contending call parks on a waiter event stored in that call's pinned stack
/// frame. Its event moves through unarmed, armed, wake-in-progress, and released
/// states; the waiter stays in its stack frame until it observes released.
/// Contending calls queue pinned waiter nodes and receive ownership in queue order.
/// The lock provides no owner-death guarantee.
/// It is not suitable for interrupt handlers, signal handlers, or async executors.
pub struct FifoRawMutex {
    state: LockState<NativeBackend>,
}

impl FifoRawMutex {
    /// Creates an unlocked mutex that can be used in static storage.
    pub const fn new() -> Self {
        Self {
            state: LockState {
                word: AtomicUsize::new(0),
                head: AtomicPtr::new(null_mut()),
                tail: AtomicPtr::new(null_mut()),
                #[cfg(test)]
                queue_depth: AtomicUsize::new(0),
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

    #[cfg(test)]
    fn queue_depth(&self) -> usize {
        NativeBackend::word_load(&self.state.queue_depth, Ordering::Relaxed)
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

    /// Makes one non-blocking attempt to acquire an idle mutex with no queued waiters.
    ///
    /// # Safety
    /// The mutex must remain alive, must not be recursively acquired, and any
    /// successful acquisition must be paired with one `unlock` by this thread
    /// before it is asynchronously cancelled or terminated.
    pub unsafe fn try_lock(&self) -> bool {
        // SAFETY: The caller upholds the lock lifetime, non-recursion, and unlock pairing contract.
        unsafe { self.state.try_lock() }
    }

    /// Releases the mutex and hands ownership to the oldest queued waiter, if any.
    ///
    /// # Safety
    /// The caller must hold this mutex from a successful `lock` or `try_lock`
    /// call, and the mutex must remain alive until this call returns.
    pub unsafe fn unlock(&self) {
        // SAFETY: The caller owns the lock and keeps it alive through this release.
        unsafe { self.state.unlock() };
    }
}

impl Default for FifoRawMutex {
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
        word: LoomAtomicUsize::new(0),
        head: LoomAtomicPtr::new(null_mut()),
        tail: LoomAtomicPtr::new(null_mut()),
        queue_depth: LoomAtomicUsize::new(0),
    }
}

#[cfg(test)]
fn loom_queue_depth(state: &LockState<LoomBackend>) -> usize {
    LoomBackend::word_load(&state.queue_depth, LoomOrdering::Relaxed)
}

#[cfg(test)]
fn has_loom_waiter(state: &LockState<LoomBackend>) -> bool {
    loom_queue_depth(state) > 0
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
fn loom_models_fifo_handoff_respects_queue_publication_order() {
    check_loom_model(|| {
        let state = LoomArc::new(new_loom_state());
        let first = pin!(Waiter::<LoomBackend>::new());
        let second = pin!(Waiter::<LoomBackend>::new());
        let first_pointer = addr_of!(*first.as_ref().get_ref()).cast_mut();
        let second_pointer = addr_of!(*second.as_ref().get_ref()).cast_mut();
        // SAFETY: This model thread owns the newly acquired lock and releases each handoff below.
        unsafe { state.lock() };

        state.acquire_queue_gate();
        state.enqueue(first_pointer);
        state.increment_test_queue_depth();
        state.release_queue_gate(true);
        state.acquire_queue_gate();
        state.enqueue(second_pointer);
        state.increment_test_queue_depth();
        state.release_queue_gate(true);
        assert!(!unsafe { state.try_lock() });

        // SAFETY: The first queued waiter is granted ownership by this release.
        unsafe { state.unlock() };
        assert_eq!(
            LoomBackend::event_load(&first.as_ref().get_ref().park, LoomOrdering::Acquire),
            3
        );
        assert_eq!(
            LoomBackend::event_load(&second.as_ref().get_ref().park, LoomOrdering::Acquire),
            0
        );
        assert!(!unsafe { state.try_lock() });

        // SAFETY: The first waiter owns the lock and transfers it to the second.
        unsafe { state.unlock() };
        assert_eq!(
            LoomBackend::event_load(&second.as_ref().get_ref().park, LoomOrdering::Acquire),
            3
        );

        // SAFETY: The second waiter owns the lock and releases the empty queue.
        unsafe { state.unlock() };
        assert_eq!(
            LoomBackend::word_load(&state.word, LoomOrdering::Acquire),
            0
        );
    });
}

#[cfg(test)]
#[test]
fn loom_models_new_waiter_after_last_handoff_cannot_bypass_grantee() {
    check_loom_model(|| {
        let state = LoomArc::new(new_loom_state());
        let acquired_signal = LoomArc::new((LoomMutex::new(false), LoomCondvar::new()));
        let release_signal = LoomArc::new((LoomMutex::new(false), LoomCondvar::new()));
        let second_acquired = LoomArc::new(LoomAtomicUsize::new(0));
        // SAFETY: This model thread owns the state until it grants the first waiter below.
        unsafe { state.lock() };

        let first_state = LoomArc::clone(&state);
        let first_acquired_signal = LoomArc::clone(&acquired_signal);
        let first_release_signal = LoomArc::clone(&release_signal);
        let first = loom_thread::spawn(move || {
            // SAFETY: The first waiter acquires and releases this live state exactly once.
            unsafe { first_state.lock() };
            let (acquired_lock, acquired_condition) = &*first_acquired_signal;
            let mut acquired = match acquired_lock.lock() {
                Ok(guard) => guard,
                Err(_) => panic!("loom acquisition signal was poisoned"),
            };
            *acquired = true;
            acquired_condition.notify_one();
            drop(acquired);

            let (release_lock, release_condition) = &*first_release_signal;
            let mut released = match release_lock.lock() {
                Ok(guard) => guard,
                Err(_) => panic!("loom release signal was poisoned"),
            };
            while !*released {
                released = match release_condition.wait(released) {
                    Ok(guard) => guard,
                    Err(_) => panic!("loom release signal was poisoned"),
                };
            }
            // SAFETY: The first waiter owns the state acquired above.
            unsafe { first_state.unlock() };
        });

        while !has_loom_waiter(&state) {
            loom_thread::yield_now();
        }
        // SAFETY: The model thread still owns the state and grants it to the queued waiter.
        unsafe { state.unlock() };
        let (acquired_lock, acquired_condition) = &*acquired_signal;
        let mut acquired = match acquired_lock.lock() {
            Ok(guard) => guard,
            Err(_) => panic!("loom acquisition signal was poisoned"),
        };
        while !*acquired {
            acquired = match acquired_condition.wait(acquired) {
                Ok(guard) => guard,
                Err(_) => panic!("loom acquisition signal was poisoned"),
            };
        }
        drop(acquired);

        let second_state = LoomArc::clone(&state);
        let second_acquired_flag = LoomArc::clone(&second_acquired);
        let second = loom_thread::spawn(move || {
            // SAFETY: The second waiter acquires and releases this live state exactly once.
            unsafe { second_state.lock() };
            second_acquired_flag.store(1, LoomOrdering::Release);
            // SAFETY: The second waiter owns the state acquired above.
            unsafe { second_state.unlock() };
        });

        while !has_loom_waiter(&state) {
            loom_thread::yield_now();
        }
        // SAFETY: The first waiter still owns the state while the second is queued.
        assert!(!unsafe { state.try_lock() });
        let (release_lock, release_condition) = &*release_signal;
        let mut released = match release_lock.lock() {
            Ok(guard) => guard,
            Err(_) => panic!("loom release signal was poisoned"),
        };
        *released = true;
        release_condition.notify_one();
        drop(released);

        assert!(first.join().is_ok());
        assert!(second.join().is_ok());
        assert_eq!(second_acquired.load(LoomOrdering::Acquire), 1);
        assert_eq!(loom_queue_depth(&state), 0);
        assert_eq!(
            LoomBackend::word_load(&state.word, LoomOrdering::Acquire),
            0
        );
    });
}

#[cfg(all(test, miri))]
#[test]
fn miri_checks_pinned_fifo_waiter_pointer_lifetimes() {
    let lock = FifoRawMutex::new();
    // SAFETY: This test thread acquires and releases the state through each simulated handoff.
    unsafe { lock.state.lock() };
    let first = pin!(Waiter::<NativeBackend>::new());
    let second = pin!(Waiter::<NativeBackend>::new());
    let first_pointer = addr_of!(*first.as_ref().get_ref()).cast_mut();
    let second_pointer = addr_of!(*second.as_ref().get_ref()).cast_mut();

    lock.state.acquire_queue_gate();
    lock.state.enqueue(first_pointer);
    lock.state.increment_test_queue_depth();
    lock.state.release_queue_gate(true);
    lock.state.acquire_queue_gate();
    lock.state.enqueue(second_pointer);
    lock.state.increment_test_queue_depth();
    lock.state.release_queue_gate(true);

    assert_eq!(
        NativeBackend::pointer_load(&lock.state.head, Ordering::Relaxed),
        first_pointer
    );
    assert_eq!(
        NativeBackend::pointer_load(&lock.state.tail, Ordering::Relaxed),
        second_pointer
    );
    // SAFETY: Both pointers refer to the still-pinned waiters linked above.
    assert_eq!(
        unsafe { NativeBackend::pointer_load(&(*first_pointer).next, Ordering::Relaxed) },
        second_pointer
    );

    // SAFETY: This test models each waiter accepting its direct handoff and releasing once.
    unsafe { lock.state.unlock() };
    assert_eq!(
        NativeBackend::event_load(&first.as_ref().get_ref().park, Ordering::Acquire),
        3
    );
    assert_eq!(
        NativeBackend::pointer_load(&lock.state.head, Ordering::Relaxed),
        second_pointer
    );
    // SAFETY: The second pinned waiter remains queued and accepts this handoff.
    unsafe { lock.state.unlock() };
    assert_eq!(
        NativeBackend::event_load(&second.as_ref().get_ref().park, Ordering::Acquire),
        3
    );
    // SAFETY: The simulated second waiter owns the lock after the handoff.
    unsafe { lock.state.unlock() };
    assert_eq!(lock.queue_depth(), 0);
    assert!(NativeBackend::pointer_load(&lock.state.head, Ordering::Relaxed).is_null());
    assert!(NativeBackend::pointer_load(&lock.state.tail, Ordering::Relaxed).is_null());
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
        array::from_fn,
        sync::{Arc, Barrier},
        thread,
        vec::Vec,
    };

    use super::FifoRawMutex;

    const ORDERED_WAITERS: usize = 4;

    struct OrderedWaiter {
        lock: Arc<FifoRawMutex>,
        id: usize,
        next_position: Arc<AtomicUsize>,
        order: Arc<[AtomicUsize; ORDERED_WAITERS]>,
        acquired: Arc<Barrier>,
        release: Arc<Barrier>,
    }

    fn spawn_ordered_waiter(waiter: OrderedWaiter) -> thread::JoinHandle<()> {
        thread::spawn(move || {
            // SAFETY: This worker pairs its one acquisition with one unlock.
            unsafe { waiter.lock.lock() };
            let position = waiter.next_position.fetch_add(1, Ordering::Relaxed);
            waiter.order[position].store(waiter.id, Ordering::Relaxed);
            waiter.acquired.wait();
            waiter.release.wait();
            // SAFETY: This worker still owns the lock acquired above.
            unsafe { waiter.lock.unlock() };
        })
    }

    fn wait_for_queue_depth(lock: &FifoRawMutex, expected: usize) {
        while lock.queue_depth() < expected {
            thread::yield_now();
        }
    }

    #[test]
    fn raw_mutex_serializes_contending_threads_and_try_lock() {
        let lock = Arc::new(FifoRawMutex::new());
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

    #[test]
    fn published_waiters_keep_fifo_order_and_late_arrivals_stay_behind() {
        let lock = Arc::new(FifoRawMutex::new());
        let acquired = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let next_position = Arc::new(AtomicUsize::new(0));
        let order = Arc::new(from_fn(|_| AtomicUsize::new(usize::MAX)));
        let mut workers = Vec::with_capacity(ORDERED_WAITERS);
        // SAFETY: The main thread owns the lock until three waiters are published.
        unsafe { lock.lock() };

        for id in 0..ORDERED_WAITERS - 1 {
            workers.push(spawn_ordered_waiter(OrderedWaiter {
                lock: Arc::clone(&lock),
                id,
                next_position: Arc::clone(&next_position),
                order: Arc::clone(&order),
                acquired: Arc::clone(&acquired),
                release: Arc::clone(&release),
            }));
            wait_for_queue_depth(&lock, id + 1);
        }

        // SAFETY: The main thread still owns the lock acquired above.
        unsafe { lock.unlock() };
        acquired.wait();
        assert_eq!(order[0].load(Ordering::Relaxed), 0);

        workers.push(spawn_ordered_waiter(OrderedWaiter {
            lock: Arc::clone(&lock),
            id: ORDERED_WAITERS - 1,
            next_position: Arc::clone(&next_position),
            order: Arc::clone(&order),
            acquired: Arc::clone(&acquired),
            release: Arc::clone(&release),
        }));
        wait_for_queue_depth(&lock, ORDERED_WAITERS - 1);

        for expected in 0..ORDERED_WAITERS {
            if expected > 0 {
                acquired.wait();
                assert_eq!(order[expected].load(Ordering::Relaxed), expected);
            }
            // SAFETY: A queued worker currently owns the mutex at each handoff point.
            assert!(!unsafe { lock.try_lock() });
            release.wait();
        }

        for worker in workers {
            assert!(worker.join().is_ok());
        }
        assert_eq!(next_position.load(Ordering::Relaxed), ORDERED_WAITERS);
    }
}
