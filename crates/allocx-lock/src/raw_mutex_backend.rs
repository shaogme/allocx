use core::{
    hint::spin_loop as hint_spin_loop,
    sync::atomic::{AtomicPtr, AtomicU32, AtomicUsize, Ordering},
};

use crate::{
    fatal::{FatalInfo, FatalPolicy},
    parking::{BackendFailure, Parking, Recheck, WakeComplete},
};

use allocx_sys::AddressWait;

#[cfg(test)]
use std::thread::yield_now;

#[cfg(test)]
use loom::{
    sync::{
        Condvar as LoomCondvar, Mutex as LoomMutex,
        atomic::{
            AtomicPtr as LoomAtomicPtr, AtomicU32 as LoomAtomicU32, AtomicUsize as LoomAtomicUsize,
            Ordering as LoomOrdering,
        },
    },
    thread as loom_thread,
};

pub(crate) trait AtomicBackend: Parking {
    type Word: Send + Sync;
    type Pointer<T: 'static>: Send + Sync;

    fn word_load(word: &Self::Word, order: Ordering) -> usize;

    fn word_store(word: &Self::Word, value: usize, order: Ordering);

    fn word_compare_exchange(
        word: &Self::Word,
        current: usize,
        new: usize,
        success: Ordering,
        failure: Ordering,
    ) -> Result<usize, usize>;

    fn word_compare_exchange_weak(
        word: &Self::Word,
        current: usize,
        new: usize,
        success: Ordering,
        failure: Ordering,
    ) -> Result<usize, usize>;

    fn pointer_new<T: 'static>(value: *mut T) -> Self::Pointer<T>;

    fn pointer_load<T: 'static>(atomic: &Self::Pointer<T>, order: Ordering) -> *mut T;

    fn pointer_store<T: 'static>(atomic: &Self::Pointer<T>, value: *mut T, order: Ordering);

    #[cfg(feature = "bench-instrumentation")]
    fn benchmark_queue_published() {}

    #[cfg(feature = "bench-instrumentation")]
    fn benchmark_queue_released() {}
}

#[cfg(feature = "bench-instrumentation")]
static WAIT_CALLS: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "bench-instrumentation")]
static WAKE_CALLS: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "bench-instrumentation")]
static QUEUE_DEPTH: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "bench-instrumentation")]
static QUEUE_DEPTH_PEAK: AtomicUsize = AtomicUsize::new(0);

/// Counts collected by the optional raw-lock benchmark instrumentation.
#[cfg(feature = "bench-instrumentation")]
pub struct BenchmarkCounters {
    /// Calls made to the platform wait primitive.
    pub wait_calls: usize,
    /// Calls made to the platform wake primitive.
    pub wake_calls: usize,
    /// Peak count of successfully enqueued waiters across instrumented raw locks.
    pub queue_depth_peak: usize,
    /// Current count of successfully enqueued waiters across instrumented raw locks.
    pub queue_depth: usize,
}

pub(crate) struct NativeBackend;

#[cfg(feature = "bench-instrumentation")]
impl NativeBackend {
    pub(crate) fn reset_benchmark_counters() {
        WAIT_CALLS.store(0, Ordering::Relaxed);
        WAKE_CALLS.store(0, Ordering::Relaxed);
        QUEUE_DEPTH.store(0, Ordering::Relaxed);
        QUEUE_DEPTH_PEAK.store(0, Ordering::Relaxed);
    }

    pub(crate) fn benchmark_counters() -> BenchmarkCounters {
        BenchmarkCounters {
            wait_calls: WAIT_CALLS.load(Ordering::Relaxed),
            wake_calls: WAKE_CALLS.load(Ordering::Relaxed),
            queue_depth_peak: QUEUE_DEPTH_PEAK.load(Ordering::Relaxed),
            queue_depth: QUEUE_DEPTH.load(Ordering::Relaxed),
        }
    }

    fn publish_queue_slot() {
        let depth = QUEUE_DEPTH.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        QUEUE_DEPTH_PEAK.fetch_max(depth, Ordering::Relaxed);
    }

    fn release_queue_slot() {
        QUEUE_DEPTH.fetch_sub(1, Ordering::Relaxed);
    }
}

impl AtomicBackend for NativeBackend {
    type Word = AtomicUsize;
    type Pointer<T: 'static> = AtomicPtr<T>;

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
        AtomicPtr::new(value)
    }

    fn pointer_load<T: 'static>(atomic: &Self::Pointer<T>, order: Ordering) -> *mut T {
        atomic.load(order)
    }

    fn pointer_store<T: 'static>(atomic: &Self::Pointer<T>, value: *mut T, order: Ordering) {
        atomic.store(value, order);
    }

    #[cfg(feature = "bench-instrumentation")]
    fn benchmark_queue_published() {
        Self::publish_queue_slot();
    }

    #[cfg(feature = "bench-instrumentation")]
    fn benchmark_queue_released() {
        Self::release_queue_slot();
    }
}

impl Parking for NativeBackend {
    type Event = AtomicU32;

    fn event_new(value: u32) -> Self::Event {
        AtomicU32::new(value)
    }

    fn event_load(event: &Self::Event, order: Ordering) -> u32 {
        event.load(order)
    }

    fn event_store(event: &Self::Event, value: u32, order: Ordering) {
        event.store(value, order);
    }

    fn event_compare_exchange(
        event: &Self::Event,
        current: u32,
        new: u32,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u32, u32> {
        event.compare_exchange(current, new, success, failure)
    }

    fn event_swap(event: &Self::Event, value: u32, order: Ordering) -> u32 {
        event.swap(value, order)
    }

    fn wait(event: &Self::Event) -> Result<Recheck, BackendFailure> {
        #[cfg(feature = "bench-instrumentation")]
        WAIT_CALLS.fetch_add(1, Ordering::Relaxed);

        // The Miri unit tests keep real atomics and substitute only the OS calls.
        #[cfg(test)]
        if cfg!(miri) {
            yield_now();
            return Ok(Recheck);
        }

        #[cfg(any(target_os = "linux", target_os = "android"))]
        return Recheck::futex(AddressWait::wait(event));

        #[cfg(target_os = "windows")]
        return Recheck::windows(AddressWait::wait(event));
    }

    fn wake(event: &Self::Event) -> Result<WakeComplete, BackendFailure> {
        #[cfg(feature = "bench-instrumentation")]
        WAKE_CALLS.fetch_add(1, Ordering::Relaxed);

        #[cfg(test)]
        if cfg!(miri) {
            yield_now();
            return Ok(WakeComplete);
        }

        #[cfg(any(target_os = "linux", target_os = "android"))]
        return WakeComplete::futex(AddressWait::wake_one(event));

        #[cfg(target_os = "windows")]
        return Ok(WakeComplete::windows(|| AddressWait::wake_one(event)));
    }

    fn spin_loop() {
        hint_spin_loop();
    }

    #[cold]
    fn fatal(info: FatalInfo) -> ! {
        FatalPolicy::terminate(info)
    }
}

#[cfg(test)]
pub(crate) struct LoomBackend;

#[cfg(test)]
pub(crate) struct LoomEvent {
    spurious: LoomAtomicU32,
    pub(crate) state: LoomAtomicU32,
    pub(crate) wake_calls: LoomAtomicUsize,
    pub(crate) wake_active: LoomAtomicUsize,
    gate: LoomMutex<()>,
    condition: LoomCondvar,
}

#[cfg(test)]
impl AtomicBackend for LoomBackend {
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
}

#[cfg(test)]
impl Parking for LoomBackend {
    type Event = LoomEvent;

    fn event_new(value: u32) -> Self::Event {
        LoomEvent {
            spurious: LoomAtomicU32::new(1),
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

    fn wait(event: &Self::Event) -> Result<Recheck, BackendFailure> {
        // At most one premature return per slot, even on a requeued LIFO waiter.
        if event.spurious.swap(0, LoomOrdering::Relaxed) != 0 {
            return Ok(Recheck);
        }
        let mut guard = event
            .gate
            .lock()
            .map_err(|_| BackendFailure::poisoned_gate())?;
        while event.state.load(LoomOrdering::Acquire) == 1 {
            guard = event
                .condition
                .wait(guard)
                .map_err(|_| BackendFailure::poisoned_gate())?;
        }
        Ok(Recheck)
    }

    fn wake(event: &Self::Event) -> Result<WakeComplete, BackendFailure> {
        event.wake_calls.fetch_add(1, LoomOrdering::Relaxed);
        event.wake_active.store(1, LoomOrdering::Relaxed);
        {
            let _guard = event
                .gate
                .lock()
                .map_err(|_| BackendFailure::poisoned_gate())?;
            event.condition.notify_one();
        }
        event.wake_active.store(0, LoomOrdering::Release);
        Ok(WakeComplete)
    }

    fn spin_loop() {
        loom_thread::yield_now();
    }

    fn fatal(info: FatalInfo) -> ! {
        panic!("unexpected mutex failure in Loom model: {info:?}")
    }
}
