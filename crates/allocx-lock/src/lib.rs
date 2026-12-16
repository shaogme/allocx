//! Target-selected, allocation-free raw parking mutexes.
//!
//! [`RawMutex`] permits barging; [`FifoRawMutex`] hands off in FIFO order.
//! The supported little-endian 64-bit ABIs are Linux x86_64/aarch64 (GNU
//! or musl), Android aarch64 and Windows x86_64 (PC, MSVC or GNU; Windows 8
//! / Server 2012 or newer). Both pointer and 32-bit atomics are required.
//!
//! Unrecoverable parking errors and detected protocol violations terminate
//! the **whole process** without unwinding, including during guard drop.
//! Pending writes and destructors may not run. See [`FatalPolicy`] for
//! opt-in best-effort diagnostics. Ordinary contention is not fatal.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![cfg(all(
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    target_has_atomic = "ptr",
    target_has_atomic = "32",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_env = "gnu", target_env = "musl")
        ),
        all(target_os = "android", target_arch = "aarch64", target_env = ""),
        all(
            target_os = "windows",
            target_arch = "x86_64",
            target_vendor = "pc",
            any(target_env = "msvc", target_env = "gnu")
        )
    )
))]

#[cfg(test)]
extern crate std;

mod fatal;
mod fifo_raw_mutex;
mod parking;
#[cfg(feature = "diagnostic-events")]
mod profile;
mod raw_mutex;
mod raw_mutex_backend;

#[cfg(feature = "diagnostic-events")]
pub use fifo_raw_mutex::ProfiledFifoRawMutex;
#[cfg(feature = "diagnostic-events")]
pub use profile::{LockCount, LockSnapshot};
#[cfg(feature = "diagnostic-events")]
pub use raw_mutex::ProfiledRawMutex;

pub use fatal::{
    AlreadyInstalled, FatalInfo, FatalLock, FatalOperation, FatalPlatform, FatalPolicy,
    FatalResult, FatalSlot,
};
pub use fifo_raw_mutex::FifoRawMutex;
pub use raw_mutex::RawMutex;

#[cfg(feature = "bench-instrumentation")]
pub use raw_mutex_backend::BenchmarkCounters;

/// Installs the immutable process-termination policy for both raw locks.
///
/// Call from the final application before starting workers. Each linked
/// instance of this crate has its own registration. The policy and slot must
/// remain mapped for the lifetime of that instance. Registration never
/// waits: a racing failure uses either the default or the complete policy.
///
/// # Errors
///
/// Returns [`AlreadyInstalled`] if any policy, including [`FatalPolicy::Abort`],
/// was previously installed. There is no unregister or reset operation.
///
/// ```
/// use allocx_lock::{FatalPolicy, FatalSlot, try_install_fatal_policy};
///
/// static RECORD: FatalSlot = FatalSlot::new();
/// static POLICY: FatalPolicy = FatalPolicy::RecordThenAbort(&RECORD);
/// assert!(try_install_fatal_policy(&POLICY).is_ok());
/// assert!(RECORD.load().is_none());
/// ```
pub fn try_install_fatal_policy(policy: &'static FatalPolicy) -> Result<(), AlreadyInstalled> {
    policy.try_install()
}

#[cfg(all(test, feature = "diagnostic-events"))]
#[test]
fn profile_wrappers_share_the_raw_lock_without_metering_quiet_access() {
    use self::LockCount::Exact;
    use std::thread::scope;

    let lifo = ProfiledRawMutex::new();
    let fifo = ProfiledFifoRawMutex::default();
    // SAFETY: The scope keeps both locks alive. The owner neither re-enters
    // nor cancels while held. Each acquisition has exactly one paired release.
    unsafe {
        lifo.unmetered().lock();
        fifo.unmetered().lock();
    }
    scope(|s| {
        s.spawn(|| {
            // SAFETY: A different thread owns the locks throughout this scope;
            // these attempts cannot succeed or enqueue.
            unsafe {
                assert!(!lifo.try_lock());
                assert!(!fifo.try_lock());
            }
        });
    });
    // SAFETY: This is the original owner. Release before starting the
    // independent metered acquisitions, without nesting or cancellation.
    unsafe {
        fifo.unmetered().unlock();
        lifo.unmetered().unlock();
        lifo.lock();
        lifo.unlock();
        fifo.lock();
        fifo.unlock();
        assert!(lifo.try_lock());
        lifo.unlock();
        assert!(fifo.try_lock());
        fifo.unlock();
    }
    for counts in [lifo.snapshot(), fifo.snapshot()] {
        assert_eq!(counts.lock_calls, Exact(1));
        assert_eq!(counts.contended_calls, Exact(0));
        assert_eq!(counts.try_calls, Exact(2));
        assert_eq!(counts.try_failed, Exact(1));
        assert_eq!(counts.enqueue_events, Exact(0));
        assert_eq!(counts.park_calls, Exact(0));
        assert_eq!(counts.wake_calls, Exact(0));
    }
}
