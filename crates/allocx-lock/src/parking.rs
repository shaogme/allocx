use core::sync::atomic::Ordering;

use crate::fatal::{FatalInfo, FatalLock, FatalOperation, FatalResult};

#[cfg(test)]
use std::{
    panic::{UnwindSafe, catch_unwind, panic_any},
    sync::{Mutex, atomic::AtomicU32},
    vec::Vec,
};

#[cfg(all(test, not(miri)))]
use crate::{
    fatal::{FatalPolicy, FatalSlot},
    raw_mutex_backend::NativeBackend,
    try_install_fatal_policy,
};
#[cfg(all(test, not(miri)))]
use std::{env, process, thread};

#[cfg(all(test, not(miri), not(target_os = "android")))]
use std::{
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[cfg(all(test, not(miri), any(target_os = "linux", target_os = "android")))]
use core::num::NonZeroU8;
#[cfg(all(test, not(miri), any(target_os = "linux", target_os = "android")))]
use std::{eprintln, format};

// Sealed static instrumentation. No event ever holds a waiter reference.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum LockEvent {
    #[cfg(feature = "diagnostic-events")]
    Lock,
    Contended,
    #[cfg(feature = "diagnostic-events")]
    Try,
    #[cfg(feature = "diagnostic-events")]
    Failed,
    Enqueue,
    Park,
    Wake,
    GateSpin,
    WakeSpin,
}

pub(crate) trait Trace {
    fn tick(&mut self, e: LockEvent);
}

impl Trace for () {
    #[inline(always)]
    fn tick(&mut self, _: LockEvent) {}
}

/// A wait return never grants ownership, even when the OS reports success.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Recheck;

/// The wake invocation has finished; this does not count woken threads.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct WakeComplete;

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct BackendFailure(FatalResult);

#[cfg(test)]
impl BackendFailure {
    pub(crate) const fn poisoned_gate() -> Self {
        Self(FatalResult::Invariant)
    }
}

impl Recheck {
    #[cfg(any(test, target_os = "linux", target_os = "android"))]
    pub(crate) fn futex(raw: isize) -> Result<Self, BackendFailure> {
        match raw {
            0 | -4 | -11 => Ok(Self), // success, EINTR, EAGAIN
            _ => Err(BackendFailure(FatalResult::Futex(raw))),
        }
    }

    #[cfg(any(test, target_os = "windows"))]
    #[inline(always)]
    pub(crate) fn windows(result: Result<(), u32>) -> Result<Self, BackendFailure> {
        result
            .map(|()| Self)
            .map_err(|code| BackendFailure(FatalResult::Win32(code)))
    }
}

impl WakeComplete {
    #[cfg(any(test, target_os = "linux", target_os = "android"))]
    pub(crate) fn futex(raw: isize) -> Result<Self, BackendFailure> {
        match raw {
            0 | 1 => Ok(Self),
            _ => Err(BackendFailure(FatalResult::Futex(raw))),
        }
    }

    #[cfg(any(test, target_os = "windows"))]
    pub(crate) fn windows(wake: impl FnOnce()) -> Self {
        // The VOID ABI has no success indicator; last error is not evidence.
        wake();
        Self
    }
}

/// The same four-state protocol protects both kinds of pinned waiter.
/// A backend must never unwind, including on a failed gate invariant.
pub(crate) trait Parking: Send + Sync + 'static {
    type Event: Send + Sync;

    fn event_new(value: u32) -> Self::Event;

    fn event_load(event: &Self::Event, order: Ordering) -> u32;

    fn event_store(event: &Self::Event, value: u32, order: Ordering);

    fn event_compare_exchange(
        event: &Self::Event,
        current: u32,
        new: u32,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u32, u32>;

    fn event_swap(event: &Self::Event, value: u32, order: Ordering) -> u32;

    fn wait(event: &Self::Event) -> Result<Recheck, BackendFailure>;

    fn wake(event: &Self::Event) -> Result<WakeComplete, BackendFailure>;

    fn spin_loop();

    fn fatal(info: FatalInfo) -> !;

    #[cfg(test)]
    fn arm_and_wait(lock: FatalLock, event: &Self::Event) {
        Self::arm_traced(lock, event, &mut ());
    }

    fn arm_traced(lock: FatalLock, event: &Self::Event, events: &mut impl Trace) {
        match Self::event_compare_exchange(event, 0, 1, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) | Err(2 | 3) => Self::wait_traced(lock, event, events),
            Err(value) => Self::fatal(lock.failure(FatalOperation::Arm, FatalResult::Event(value))),
        }
    }

    #[cfg(test)]
    fn wait_until_released(lock: FatalLock, event: &Self::Event) {
        Self::wait_traced(lock, event, &mut ());
    }

    fn wait_traced(lock: FatalLock, event: &Self::Event, events: &mut impl Trace) {
        loop {
            match Self::event_load(event, Ordering::Acquire) {
                1 => {
                    events.tick(LockEvent::Park);
                    match Self::wait(event) {
                        Ok(Recheck) => {}
                        Err(BackendFailure(result)) => {
                            Self::fatal(lock.failure(FatalOperation::Wait, result))
                        }
                    }
                }
                2 => {
                    events.tick(LockEvent::WakeSpin);
                    Self::spin_loop()
                }
                3 => return,
                value => {
                    Self::fatal(lock.failure(FatalOperation::Observe, FatalResult::Event(value)))
                }
            }
        }
    }

    fn notify_waiter(lock: FatalLock, event: &Self::Event) -> u32 {
        let previous = Self::event_swap(event, 2, Ordering::AcqRel);
        match previous {
            0 => {}
            1 => match Self::wake(event) {
                Ok(WakeComplete) => {}
                Err(BackendFailure(result)) => {
                    Self::fatal(lock.failure(FatalOperation::Wake, result))
                }
            },
            value => Self::fatal(lock.failure(FatalOperation::Notify, FatalResult::Event(value))),
        }
        // Final notifier access. The waiter may immediately reuse the slot
        // (LIFO) or return with ownership and destroy its stack frame (FIFO).
        Self::event_store(event, 3, Ordering::Release);
        previous
    }
}

#[cfg(test)]
#[test]
fn futex_wait_and_wake_classify_independently() {
    for raw in [0, -4, -11] {
        assert_eq!(Recheck::futex(raw), Ok(Recheck));
    }
    for raw in [isize::MIN, -110, -14, -1, 1, 2, isize::MAX] {
        assert_eq!(
            Recheck::futex(raw),
            Err(BackendFailure(FatalResult::Futex(raw)))
        );
    }
    for raw in [0, 1] {
        assert_eq!(WakeComplete::futex(raw), Ok(WakeComplete));
    }
    for raw in [isize::MIN, -11, -4, -1, 2, isize::MAX] {
        assert_eq!(
            WakeComplete::futex(raw),
            Err(BackendFailure(FatalResult::Futex(raw)))
        );
    }
}

#[cfg(test)]
#[test]
fn windows_keeps_wait_failures_distinct_and_completes_void_wake() {
    assert_eq!(Recheck::windows(Ok(())), Ok(Recheck));
    for code in [0, 1460, 0x8000_0000, u32::MAX] {
        assert_eq!(
            Recheck::windows(Err(code)),
            Err(BackendFailure(FatalResult::Win32(code)))
        );
    }
    let mut completed = false;
    assert_eq!(WakeComplete::windows(|| completed = true), WakeComplete);
    assert!(completed);
}

#[cfg(test)]
#[derive(Debug, Eq, PartialEq)]
enum Access {
    Arm {
        current: u32,
        new: u32,
        success: Ordering,
        failure: Ordering,
    },
    Read(u32),
    Wait,
    Swap,
    Wake(u32),
    Store(u32),
}

#[cfg(test)]
const EXPECTED_ARM: Access = Access::Arm {
    current: 0,
    new: 1,
    success: Ordering::AcqRel,
    failure: Ordering::Acquire,
};

#[cfg(test)]
struct DetachedEvent {
    state: AtomicU32,
    accesses: Mutex<Vec<Access>>,
    waits: AtomicU32,
    raw: isize,
    win32_error: Option<u32>,
}

#[cfg(test)]
impl DetachedEvent {
    fn log(&self, action: Access) {
        let mut accesses = self.accesses.lock().expect("inspect detached trace");
        assert!(
            accesses.len() < 12,
            "repeated work after a terminal decision"
        );
        accesses.push(action);
    }

    fn check(&self, expected: &[Access]) {
        assert_eq!(*self.accesses.lock().expect("read trace"), expected);
    }
}

#[cfg(test)]
struct Scripted;

#[cfg(test)]
impl Parking for Scripted {
    type Event = DetachedEvent;

    fn event_new(value: u32) -> Self::Event {
        DetachedEvent {
            state: AtomicU32::new(value),
            accesses: Mutex::new(Vec::new()),
            waits: AtomicU32::new(0),
            raw: 0,
            win32_error: None,
        }
    }

    fn event_load(event: &Self::Event, order: Ordering) -> u32 {
        assert_eq!(order, Ordering::Acquire);
        let observed = event.state.load(order);
        event.log(Access::Read(observed));
        if observed == 2 {
            // Simulate the notifier completing only after this observation.
            event.state.store(3, Ordering::Release);
        }
        observed
    }

    fn event_store(event: &Self::Event, value: u32, order: Ordering) {
        assert_eq!(order, Ordering::Release);
        event.log(Access::Store(value));
        event.state.store(value, order);
    }

    fn event_compare_exchange(
        event: &Self::Event,
        current: u32,
        new: u32,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u32, u32> {
        event.log(Access::Arm {
            current,
            new,
            success,
            failure,
        });
        event.state.compare_exchange(current, new, success, failure)
    }

    fn event_swap(event: &Self::Event, value: u32, order: Ordering) -> u32 {
        event.log(Access::Swap);
        assert_eq!((value, order), (2, Ordering::AcqRel));
        event.state.swap(value, order)
    }

    fn wait(event: &Self::Event) -> Result<Recheck, BackendFailure> {
        event.log(Access::Wait);
        if let Some(code) = event.win32_error {
            return Recheck::windows(Err(code));
        }
        let reply = Recheck::futex(event.raw);
        if reply.is_ok() && event.waits.fetch_add(1, Ordering::Relaxed) == 1 {
            // Only the second return sees a notification in progress.
            event.state.store(2, Ordering::Release);
        }
        reply
    }

    fn wake(event: &Self::Event) -> Result<WakeComplete, BackendFailure> {
        event.log(Access::Wake(event.state.load(Ordering::Relaxed)));
        WakeComplete::futex(event.raw)
    }

    fn spin_loop() {}

    fn fatal(info: FatalInfo) -> ! {
        // This test backend operates exclusively on detached scripted values:
        // it does not implement AtomicBackend and cannot publish a waiter.
        panic_any(info)
    }
}

#[cfg(test)]
fn expect_terminal(info: FatalInfo, operation: impl FnOnce() + UnwindSafe) {
    let marker = catch_unwind(operation).expect_err("operation must not return");
    assert_eq!(marker.downcast_ref::<FatalInfo>(), Some(&info));
}

#[cfg(test)]
#[test]
fn both_algorithms_recheck_the_same_slot_until_notification_finishes() {
    for lock in [FatalLock::Lifo, FatalLock::Fifo] {
        for raw in [0, -11, -4] {
            let mut event = Scripted::event_new(0);
            event.raw = raw;
            Scripted::arm_and_wait(lock, &event);
            event.check(&[
                EXPECTED_ARM,
                Access::Read(1),
                Access::Wait,
                Access::Read(1),
                Access::Wait,
                Access::Read(2),
                Access::Read(3),
            ]);
        }
        let event = Scripted::event_new(2);
        Scripted::arm_and_wait(lock, &event);
        event.check(&[EXPECTED_ARM, Access::Read(2), Access::Read(3)]);
        let event = Scripted::event_new(3);
        Scripted::arm_and_wait(lock, &event);
        event.check(&[EXPECTED_ARM, Access::Read(3)]);
        let event = Scripted::event_new(0);
        assert_eq!(Scripted::notify_waiter(lock, &event), 0);
        event.check(&[Access::Swap, Access::Store(3)]);
        for raw in [0, 1] {
            let mut event = Scripted::event_new(1);
            event.raw = raw;
            assert_eq!(Scripted::notify_waiter(lock, &event), 1);
            event.check(&[Access::Swap, Access::Wake(2), Access::Store(3)]);
        }
    }
}

#[cfg(test)]
#[test]
fn fatal_wait_and_wake_never_retry_or_complete_a_handoff() {
    for lock in [FatalLock::Lifo, FatalLock::Fifo] {
        for result in [FatalResult::Futex(-14), FatalResult::Win32(0xf012_3456)] {
            let mut event = Scripted::event_new(0);
            event.raw = -14;
            if let FatalResult::Win32(code) = result {
                event.win32_error = Some(code);
            }
            expect_terminal(lock.failure(FatalOperation::Wait, result), || {
                Scripted::arm_and_wait(lock, &event);
            });
            event.check(&[EXPECTED_ARM, Access::Read(1), Access::Wait]);
            assert_eq!(event.state.load(Ordering::Relaxed), 1);
        }
        for raw in [-11, -4, 2, isize::MIN] {
            let mut event = Scripted::event_new(1);
            event.raw = raw;
            expect_terminal(
                lock.failure(FatalOperation::Wake, FatalResult::Futex(raw)),
                || {
                    Scripted::notify_waiter(lock, &event);
                },
            );
            event.check(&[Access::Swap, Access::Wake(2)]);
            assert_eq!(event.state.load(Ordering::Relaxed), 2);
        }
    }
}

#[cfg(test)]
#[test]
fn invalid_events_use_the_already_observed_value_and_stop() {
    for lock in [FatalLock::Lifo, FatalLock::Fifo] {
        let event = Scripted::event_new(1);
        expect_terminal(
            lock.failure(FatalOperation::Arm, FatalResult::Event(1)),
            || {
                Scripted::arm_and_wait(lock, &event);
            },
        );
        event.check(&[EXPECTED_ARM]);
        let event = Scripted::event_new(u32::MAX);
        expect_terminal(
            lock.failure(FatalOperation::Observe, FatalResult::Event(u32::MAX)),
            || {
                Scripted::wait_until_released(lock, &event);
            },
        );
        event.check(&[Access::Read(u32::MAX)]);
        let event = Scripted::event_new(3);
        expect_terminal(
            lock.failure(FatalOperation::Notify, FatalResult::Event(3)),
            || {
                Scripted::notify_waiter(lock, &event);
            },
        );
        event.check(&[Access::Swap]);
    }
}

#[cfg(all(test, not(miri)))]
struct UnwindCanary;

#[cfg(all(test, not(miri)))]
impl Drop for UnwindCanary {
    fn drop(&mut self) {
        process::exit(98);
    }
}

#[cfg(all(test, not(miri)))]
fn run_fatal_worker(mode: &str, phase: impl Fn(&str) + Send + 'static) -> ! {
    static SLOT: FatalSlot = FatalSlot::new();
    static RECORD: FatalPolicy = FatalPolicy::RecordThenAbort(&SLOT);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    static CUSTOM: FatalPolicy = FatalPolicy::ExitGroup {
        status: NonZeroU8::new(91).expect("nonzero test status"),
        record: Some(&SLOT),
    };

    phase("entered");
    match mode {
        "default" => {}
        "record" => try_install_fatal_policy(&RECORD).expect("fresh child registry"),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "custom" => try_install_fatal_policy(&CUSTOM).expect("fresh child registry"),
        _ => panic!("unknown child mode"),
    }
    phase("installed");
    // No live mutex or waiter. The syscall must terminate the parked observer,
    // not merely the worker which encounters the preset terminal status.
    let worker = thread::spawn(move || {
        let _canary = UnwindCanary;
        phase("worker-ready");
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let status = Recheck::futex(-14);
        #[cfg(target_os = "windows")]
        let status = Recheck::windows(Err(0x8000_0001));
        let BackendFailure(reason) = status.expect_err("preset fatal status");
        phase("pre-fatal");
        NativeBackend::fatal(FatalLock::Lifo.failure(FatalOperation::Wait, reason))
    });
    let _ = worker.join();
    panic!("terminating a worker alone is not sufficient");
}

// Linux also builds this helper so the actual worker/host protocol can be
// exercised without an Android image; that is not an Android ABI test.
#[cfg(all(test, not(miri), any(target_os = "android", target_os = "linux")))]
#[test]
#[ignore = "explicit host runner checks three fresh processes and their exit statuses"]
fn android_fatal_probe() {
    let token = env::var("ALLOCX_TEST_FATAL_TOKEN").expect("host token");
    assert!(token.len() == 32 && token.bytes().all(|b| b.is_ascii_hexdigit()));
    let mode = env::var("ALLOCX_TEST_FATAL_CHILD").expect("host mode");
    let message = format!("ALLOCX_FATAL {token} {mode} {}", process::id());
    run_fatal_worker(&mode, move |stage| eprintln!("{message} {stage}"));
}

#[cfg(all(test, not(miri), not(target_os = "android")))]
#[test]
fn fatal_terminates_entire_process() {
    const MARKER: &str = "ALLOCX_TEST_FATAL_CHILD";
    if let Ok(mode) = env::var(MARKER) {
        run_fatal_worker(&mode, |_| {});
    }
    #[cfg(target_os = "linux")]
    let cases = [("default", 70), ("record", 70), ("custom", 91)];
    #[cfg(target_os = "windows")]
    let cases = [
        ("default", 0xc000_0409u32 as i32),
        ("record", 0xc000_0409u32 as i32),
    ];
    for (mode, expected) in cases {
        let mut child = Command::new(env::current_exe().expect("test binary"))
            .args(["--exact", "parking::fatal_terminates_entire_process"])
            .env(MARKER, mode)
            .stdout(Stdio::null())
            .spawn()
            .expect("start isolated termination test");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = child.try_wait().expect("poll termination child") {
                assert_eq!(
                    status.code(),
                    Some(expected),
                    "unexpected {mode} exit: {status}"
                );
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("termination child timed out in mode {mode}");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(all(test, feature = "diagnostic-events"))]
#[test]
fn detail_wait_and_wake_count_os_branches_not_notification_intent() {
    use crate::profile::{Counters, Delta, LockCount::Exact};
    for algorithm in [FatalLock::Lifo, FatalLock::Fifo] {
        let mut d = Delta::default();
        let counters = Counters::new();
        {
            let mut event = Scripted::event_new(0);
            event.raw = -4;
            Scripted::arm_traced(algorithm, &event, &mut d);
            event.check(&[
                EXPECTED_ARM,
                Access::Read(1),
                Access::Wait,
                Access::Read(1),
                Access::Wait,
                Access::Read(2),
                Access::Read(3),
            ]);
        }
        for armed in [0, 1] {
            let event = Scripted::event_new(armed);
            if Scripted::notify_waiter(algorithm, &event) == 1 {
                d.tick(LockEvent::Wake)
            }
            // Last access to the event was the store of 3. Drop before merging.
        }
        counters.merge(d);
        let s = counters.snapshot();
        assert_eq!(s.park_calls, Exact(2));
        assert_eq!(s.wake_spin_hints, Exact(1));
        assert_eq!(s.wake_calls, Exact(1));
    }
}
