#[cfg(test)]
mod model;

use core::{
    marker::PhantomPinned,
    pin::{Pin, pin},
    ptr::{NonNull, from_ref, null_mut},
    sync::atomic::{AtomicPtr, AtomicUsize, Ordering},
};

use crate::{
    fatal::{FatalLock, FatalOperation, FatalResult},
    parking::{LockEvent as Event, Trace},
    raw_mutex_backend::{AtomicBackend, NativeBackend},
};

#[cfg(feature = "bench-instrumentation")]
use crate::raw_mutex_backend::BenchmarkCounters;

#[cfg(test)]
use crate::{
    parking::{Parking, Recheck},
    raw_mutex_backend::LoomBackend,
};
#[cfg(test)]
use loom::{
    cell::UnsafeCell as LoomUnsafeCell,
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
    eprintln,
    sync::{
        Arc,
        atomic::{AtomicBool as StdAtomicBool, AtomicUsize as StdAtomicUsize},
        mpsc,
    },
    thread,
    time::Duration,
};

#[cfg(feature = "diagnostic-events")]
use crate::profile::{Counters, Delta, LockSnapshot};

const ALGORITHM: FatalLock = FatalLock::Lifo;
const LOCKED: usize = 1;
const QUEUE_GATE: usize = 2;
const QUEUED: usize = 4;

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
}

#[must_use]
struct QueueGate<'a, B: AtomicBackend> {
    lock: &'a LockState<B>,
    observed: usize,
}

#[must_use]
struct PendingWake<B: AtomicBackend> {
    event: NonNull<B::Event>,
}

impl<B: AtomicBackend> PendingWake<B> {
    fn notify(self, events: &mut impl Trace) {
        // SAFETY: Only the gate holder that unlinked this waiter can issue a wake.
        // The waiter is pinned until it sees completion. Borrow only the event;
        // publishing completion is the last access, even on the metered path.
        let event = unsafe { self.event.as_ref() };
        if B::notify_waiter(ALGORITHM, event) == 1 {
            events.tick(Event::Wake);
        }
    }
}

impl<'a, B: AtomicBackend> QueueGate<'a, B> {
    fn enter(lock: &'a LockState<B>, events: &mut impl Trace) -> Self {
        loop {
            let observed = B::word_load(&lock.word, Ordering::Relaxed);
            if observed & QUEUE_GATE == 0
                && B::word_compare_exchange_weak(
                    &lock.word,
                    observed,
                    observed | QUEUE_GATE,
                    Ordering::Acquire,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                return Self { lock, observed };
            }
            events.tick(Event::GateSpin);
            B::spin_loop();
        }
    }

    fn is_locked(&self) -> bool {
        self.observed & LOCKED != 0
    }

    fn head(&self) -> *mut Waiter<B> {
        let head = B::pointer_load(&self.lock.head, Ordering::Relaxed);
        if (self.observed & QUEUED == 0) != head.is_null() {
            B::fatal(ALGORITHM.failure(FatalOperation::QueuePresence, FatalResult::Invariant));
        }
        head
    }

    fn finish(self, word: usize) {
        // All head/next publications go through this store. The next gate
        // acquire reads it or a release sequence through a flags-only RMW.
        B::word_store(&self.lock.word, word, Ordering::Release);
    }

    fn acquire_while_open(self) {
        let word = self.observed | LOCKED;
        self.finish(word);
    }

    /// # Safety
    /// The waiter must be unqueued and idle. Its owner must keep it pinned and
    /// not exit or reset it until observing this enqueue's completion.
    unsafe fn push(self, waiter: Pin<&Waiter<B>>) {
        let waiter = waiter.get_ref();
        // Read the live head *under the gate*, never before an address CAS.
        B::pointer_store(&waiter.next, self.head(), Ordering::Relaxed);
        B::pointer_store(
            &self.lock.head,
            from_ref(waiter).cast_mut(),
            Ordering::Relaxed,
        );
        #[cfg(feature = "bench-instrumentation")]
        B::benchmark_queue_published();
        self.finish(LOCKED | QUEUED);
    }

    fn unlock_and_detach(self) -> Option<PendingWake<B>> {
        if !self.is_locked() {
            B::fatal(ALGORITHM.failure(FatalOperation::UnownedRelease, FatalResult::Invariant));
        }
        let Some(head) = NonNull::new(self.head()) else {
            self.finish(0);
            return None;
        };
        // SAFETY: The current head was published pinned and is still linked
        // under this gate. Only this pop can obtain the right to notify it.
        let head = unsafe { head.as_ref() };
        let next = B::pointer_load(&head.next, Ordering::Relaxed);
        B::pointer_store(&self.lock.head, next, Ordering::Relaxed);
        let pending = PendingWake {
            event: NonNull::from(&head.park),
        };
        #[cfg(feature = "bench-instrumentation")]
        B::benchmark_queue_released();
        // Deliberately allow barging, including while a wake is in flight.
        // No queue pointer except the detached event may escape the gate.
        self.finish(if next.is_null() { 0 } else { QUEUED });
        Some(pending)
    }
}

impl<B: AtomicBackend> LockState<B> {
    unsafe fn lock(&self) {
        // SAFETY: Identical lifetime and pairing requirements.
        unsafe { self.lock_traced(&mut ()) };
    }

    unsafe fn lock_traced(&self, events: &mut impl Trace) {
        if !self.try_acquire() {
            self.contend(events);
        }
    }

    #[cold]
    fn contend(&self, events: &mut impl Trace) {
        events.tick(Event::Contended);
        let waiter = pin!(Waiter::<B>::new());
        let waiter = waiter.as_ref();

        loop {
            let gate = QueueGate::enter(self, events);
            if !gate.is_locked() {
                gate.acquire_while_open();
                return;
            }

            // SAFETY: This stack slot stays pinned; sealed tracing and
            // parking cannot unwind. Reuse follows Acquire on completion.
            unsafe { gate.push(waiter) };
            events.tick(Event::Enqueue);
            B::arm_traced(ALGORITHM, &waiter.park, events);
            B::event_store(&waiter.park, 0, Ordering::Relaxed);
            if self.try_acquire() {
                return;
            }
        }
    }

    fn try_acquire(&self) -> bool {
        let observed = B::word_load(&self.word, Ordering::Relaxed);
        observed & (LOCKED | QUEUE_GATE) == 0
            && B::word_compare_exchange(
                &self.word,
                observed,
                observed | LOCKED,
                Ordering::Acquire,
                Ordering::Relaxed,
            )
            .is_ok()
    }

    unsafe fn try_lock(&self) -> bool {
        self.try_acquire()
    }

    unsafe fn unlock(&self) {
        // SAFETY: Caller already holds the lock.
        unsafe { self.unlock_traced(&mut ()) };
    }

    unsafe fn unlock_traced(&self, events: &mut impl Trace) {
        if !self.try_release_empty(B::word_load(&self.word, Ordering::Relaxed)) {
            self.unlock_contended(events);
        }
    }

    fn try_release_empty(&self, observed: usize) -> bool {
        // An observed queue or gate routes directly to the gated release.
        // The relaxed observation cannot authorize publishing the unlock.
        observed == LOCKED
            && B::word_compare_exchange(&self.word, LOCKED, 0, Ordering::Release, Ordering::Relaxed)
                .is_ok()
    }

    #[cold]
    fn unlock_contended(&self, events: &mut impl Trace) {
        if let Some(wake) = QueueGate::enter(self, events).unlock_and_detach() {
            wake.notify(events);
        }
    }
}

/// An exclusive, non-recursive process-local mutex with a gated waiter stack.
///
/// A contending call parks on a waiter event stored in that call's pinned stack
/// frame. Its event moves through unarmed, armed, wake-in-progress, and released
/// states; the waiter stays in its stack frame until it observes released. The
/// lock uses a LIFO queue, allows barging, and provides no owner-death guarantee.
/// A short queue gate protects links, not the caller's critical section or
/// system wait and wake calls.
/// It is not suitable for interrupt handlers, signal handlers, or async executors.
/// Unrecoverable parking or protocol errors terminate the whole process
/// without unwinding (see [`crate::FatalPolicy`]).
pub struct RawMutex {
    state: LockState<NativeBackend>,
}

impl RawMutex {
    /// Creates an unlocked mutex that can be used in static storage.
    pub const fn new() -> Self {
        Self {
            state: LockState {
                word: AtomicUsize::new(0),
                head: AtomicPtr::new(null_mut()),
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
    /// thread must not be asynchronously cancelled or terminated while this
    /// call is in progress or while it owns the lock. After this call returns, it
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
    /// call, keep the mutex alive, and not be asynchronously cancelled or
    /// terminated before this call (including notification) completes.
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

#[cfg(feature = "diagnostic-events")]
/// Experimental per-instance counters, independent of benchmark
/// instrumentation. The underlying lock's safety contract applies.
pub struct ProfiledRawMutex {
    raw: RawMutex,
    stats: Counters,
}

#[cfg(feature = "diagnostic-events")]
impl Default for ProfiledRawMutex {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "diagnostic-events")]
impl ProfiledRawMutex {
    /// Creates an unlocked instance with zero observations.
    pub const fn new() -> Self {
        Self {
            raw: RawMutex::new(),
            stats: Counters::new(),
        }
    }

    /// Reads independent event counters without acquiring or parking.
    pub fn snapshot(&self) -> LockSnapshot {
        self.stats.snapshot()
    }

    /// Raw unmetered access for observation. Uses the same lock.
    pub fn unmetered(&self) -> &RawMutex {
        &self.raw
    }

    /// # Safety
    /// No recursion, cancellation or forced termination. Pair with
    /// one unlock by the acquiring thread; keep the lock alive.
    pub unsafe fn lock(&self) {
        let mut d = Delta::default();
        // SAFETY: The caller supplies the original lock contract.
        unsafe {
            self.raw.state.lock_traced(&mut d);
        }
        d.tick(Event::Lock);
        self.stats.merge(d);
    }

    /// # Safety
    /// As for lock; only a successful acquisition requires unlock.
    pub unsafe fn try_lock(&self) -> bool {
        // SAFETY: The caller supplies the original lock contract.
        let success = unsafe { self.raw.try_lock() };
        let mut d = Delta::default();
        d.tick(Event::Try);
        if !success {
            d.tick(Event::Failed);
        }
        self.stats.merge(d);
        success
    }

    /// # Safety
    /// The caller holds this lock and keeps it alive for the call.
    pub unsafe fn unlock(&self) {
        let mut d = Delta::default();
        // SAFETY: The caller owns the acquisition. After release
        // only this frame's local counters and the lock are read.
        unsafe {
            self.raw.state.unlock_traced(&mut d);
        }
        self.stats.merge(d);
    }
}

#[cfg(test)]
#[test]
fn gated_lifo_unlinks_before_notify_and_allows_barging() {
    let lock = RawMutex::new();
    let first = pin!(Waiter::<NativeBackend>::new());
    let second = pin!(Waiter::<NativeBackend>::new());
    let first = first.as_ref();
    let second = second.as_ref();
    let state = &lock.state;

    // SAFETY: This thread owns the simulated lock, and each test node
    // remains pinned through its notification.
    unsafe { state.lock() };
    let before_queue = NativeBackend::word_load(&state.word, Ordering::Relaxed);
    let gate = QueueGate::enter(state, &mut ());
    assert!(!state.try_acquire());
    assert!(!state.try_release_empty(before_queue));
    unsafe { gate.push(first) };
    assert!(!state.try_release_empty(before_queue));
    unsafe { QueueGate::enter(state, &mut ()).push(second) };

    let newest = QueueGate::enter(state, &mut ())
        .unlock_and_detach()
        .expect("newest waiter was detached");
    assert_eq!(
        NativeBackend::word_load(&state.word, Ordering::Relaxed),
        QUEUED
    );
    assert_eq!(
        NativeBackend::event_load(&second.park, Ordering::Relaxed),
        0
    );

    let gate = QueueGate::enter(state, &mut ());
    assert!(
        !state.try_acquire(),
        "failed immediately while the gate was busy"
    );
    gate.finish(QUEUED);

    // A new owner can take and release the lock before the prior wake completes.
    assert!(state.try_acquire());
    let oldest = QueueGate::enter(state, &mut ())
        .unlock_and_detach()
        .expect("oldest waiter was detached");
    newest.notify(&mut ());
    assert_eq!(NativeBackend::event_load(&first.park, Ordering::Acquire), 0);
    assert_eq!(
        NativeBackend::event_load(&second.park, Ordering::Acquire),
        3
    );
    oldest.notify(&mut ());
    assert_eq!(NativeBackend::event_load(&first.park, Ordering::Acquire), 3);

    assert!(state.try_acquire());
    NativeBackend::event_store(&second.park, 0, Ordering::Relaxed);
    // SAFETY: The second slot is still pinned and has observed the first
    // notification's completion. This round is a new publication.
    unsafe { QueueGate::enter(state, &mut ()).push(second) };
    unsafe { state.unlock() };
    assert_eq!(
        NativeBackend::event_load(&second.park, Ordering::Acquire),
        3
    );
    assert_eq!(NativeBackend::word_load(&state.word, Ordering::Relaxed), 0);
}

#[cfg(all(test, miri))]
#[test]
fn miri_tracks_gated_lifo_waiter_lifetimes() {
    let lock = RawMutex::new();
    let writes = StdAtomicUsize::new(0);

    for expected in 1..=4 {
        thread::scope(|scope| {
            // SAFETY: The scoped threads preserve the lock life and pair
            // every success with exactly one unlock on the same thread.
            unsafe { lock.lock() };
            scope.spawn(|| {
                unsafe { lock.lock() };
                let before = writes.load(Ordering::Relaxed);
                writes.store(before + 1, Ordering::Relaxed);
                unsafe { lock.unlock() };
            });
            while NativeBackend::word_load(&lock.state.word, Ordering::Relaxed) & QUEUED == 0 {
                thread::yield_now();
            }
            // The child may leave its stack slot as soon as it sees the
            // completed event, without waiting for this caller to join.
            unsafe { lock.unlock() };
        });
        assert_eq!(writes.load(Ordering::Relaxed), expected);
    }
}

#[cfg(test)]
#[test]
fn slow_acquirer_rechecks_after_empty_owner_releases() {
    let lock = RawMutex::new();
    let state = &lock.state;

    assert!(state.try_acquire());
    assert!(!state.try_acquire());
    // SAFETY: The old owner releases before the contender enters the gate.
    unsafe { state.unlock() };
    state.contend(&mut ());
    assert_eq!(
        NativeBackend::word_load(&state.word, Ordering::Relaxed),
        LOCKED
    );
    unsafe { state.unlock() };
}

#[cfg(test)]
fn new_loom_state() -> LockState<LoomBackend> {
    LockState {
        word: LoomAtomicUsize::new(0),
        head: LoomAtomicPtr::new(null_mut()),
    }
}

#[cfg(test)]
fn has_loom_waiter(state: &LockState<LoomBackend>) -> bool {
    LoomBackend::word_load(&state.word, LoomOrdering::Acquire) & QUEUED != 0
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
            LoomBackend::arm_and_wait(ALGORITHM, &waiter_event);
            assert_eq!(waiter_event.state.load(LoomOrdering::Acquire), 3);
            assert_eq!(waiter_event.wake_active.load(LoomOrdering::Acquire), 0);
        });
        let notifier_event = LoomArc::clone(&event);
        let notifier_result = LoomArc::clone(&notified_from);
        let notifier = loom_thread::spawn(move || {
            let previous = LoomBackend::notify_waiter(ALGORITHM, &notifier_event);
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
struct Enqueues {
    count: LoomMutex<usize>,
    ready: LoomCondvar,
}

#[cfg(test)]
impl Enqueues {
    fn new() -> Self {
        Self {
            count: LoomMutex::new(0),
            ready: LoomCondvar::new(),
        }
    }

    fn wait_for_two(&self) {
        let mut count = self.count.lock().expect("publication counter");
        while *count < 2 {
            count = self.ready.wait(count).expect("publication counter");
        }
    }
}

#[cfg(test)]
struct SharedEnqueues(LoomArc<Enqueues>);

#[cfg(test)]
impl Trace for SharedEnqueues {
    fn tick(&mut self, event: Event) {
        if matches!(event, Event::Enqueue) {
            *self.0.count.lock().expect("publication counter") += 1;
            self.0.ready.notify_one();
        }
    }
}

#[cfg(test)]
#[test]
fn loom_gated_lifo_two_waiters_see_payload_updates() {
    for bound in [2, 3] {
        let mut builder = LoomBuilder::new();
        builder.preemption_bound = Some(bound);
        builder.max_permutations = Some(1024);
        builder.checkpoint_interval = 32;
        let checked = Arc::new(StdAtomicUsize::new(0));
        let observed = Arc::clone(&checked);
        // A bounded sample of production transitions. The separate identity
        // model explores address reuse without a pointer or OS dependency.
        builder.check(move || {
            let state = LoomArc::new(new_loom_state());
            let enqueues = LoomArc::new(Enqueues::new());
            let payload = LoomArc::new(LoomUnsafeCell::new(0usize));
            // SAFETY: The initial holder keeps the lock until both other
            // threads have published their pinned nodes.
            unsafe { state.lock() };
            let start = || {
                let state = LoomArc::clone(&state);
                let enqueues = LoomArc::clone(&enqueues);
                let payload = LoomArc::clone(&payload);
                loom_thread::spawn(move || {
                    // SAFETY: This model allocation remains alive; a read
                    // and write happen while held, followed by one unlock.
                    unsafe {
                        state.lock_traced(&mut SharedEnqueues(enqueues));
                        payload.with_mut(|p| *p += 1);
                        state.unlock();
                    }
                })
            };
            let first = start();
            let second = start();
            enqueues.wait_for_two();
            // This write happens after the staging counters, so the
            // release/acquire of the tested lock must carry it to readers.
            unsafe {
                payload.with_mut(|p| *p = 17);
                state.unlock();
            }
            assert!(first.join().is_ok());
            assert!(second.join().is_ok());
            payload.with(|p| {
                // SAFETY: Neither worker can still access this value.
                assert_eq!(unsafe { *p }, 19);
            });
            assert_eq!(
                LoomBackend::word_load(&state.word, LoomOrdering::Relaxed),
                0
            );
            observed.fetch_add(1, Ordering::Relaxed);
        });
        let schedules = checked.load(Ordering::Relaxed);
        assert!(schedules > 0);
        eprintln!("LIFO Loom bound {bound}: {schedules} schedules");
    }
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
            assert_eq!(NativeBackend::notify_waiter(ALGORITHM, &event), 1);
        }

        let waiter_event = Arc::clone(&event);
        let (ready, started) = mpsc::channel();
        let waiter = thread::spawn(move || {
            ready.send(()).expect("waiter reports its start");
            NativeBackend::wait_until_released(ALGORITHM, &waiter_event);
        });

        started.recv().expect("waiter reports its start");
        if !notify_early {
            thread::sleep(Duration::from_millis(10));
            assert_eq!(NativeBackend::notify_waiter(ALGORITHM, &event), 1);
        }
        waiter.join().expect("waiter observes final notification");
        assert_eq!(NativeBackend::event_load(&event, Ordering::Acquire), 3);
    }
}

#[cfg(test)]
#[test]
fn native_backend_wait_returns_when_event_is_no_longer_armed() {
    let event = NativeBackend::event_new(2);

    assert_eq!(NativeBackend::wait(&event), Ok(Recheck));

    assert_eq!(NativeBackend::event_load(&event, Ordering::Acquire), 2);
}

#[cfg(test)]
#[test]
fn unarmed_waiter_notification_skips_backend_wake() {
    let event = NativeBackend::event_new(0);

    assert_eq!(NativeBackend::notify_waiter(ALGORITHM, &event), 0);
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
