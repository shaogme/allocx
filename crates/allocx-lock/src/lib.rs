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
mod profile;
#[cfg(feature = "diagnostic-events")]
pub use fifo_raw_mutex::ProfiledFifoRawMutex;
#[cfg(feature = "diagnostic-events")]
pub use profile::{LockCount, LockSnapshot};
#[cfg(feature = "diagnostic-events")]
pub use raw_mutex::ProfiledRawMutex;
mod fifo_raw_mutex;
mod parking;
mod raw_mutex;
mod raw_mutex_backend;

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
