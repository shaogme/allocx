//! Synchronization wrappers for allocator state.
#![no_std]

#[cfg(target_has_atomic = "8")]
mod spin;

#[cfg(all(
    feature = "parking-mutex",
    target_has_atomic = "ptr",
    target_has_atomic = "32",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
mod mutex;

#[cfg(target_has_atomic = "8")]
pub use spin::SpinLock;

#[cfg(all(
    feature = "parking-mutex",
    target_has_atomic = "ptr",
    target_has_atomic = "32",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
pub use mutex::{FairMutex, Mutex, MutexGuard};

#[cfg(all(
    feature = "parking-mutex",
    not(all(
        target_has_atomic = "ptr",
        target_has_atomic = "32",
        any(
            all(
                target_os = "linux",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ),
            all(target_os = "android", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64")
        )
    ))
))]
compile_error!("allocx-sync parking-mutex is unsupported on this target");
