//! Synchronization wrappers for allocator state.
//!
//! With `parking-mutex`, unrecoverable OS wait/wake errors and detected
//! protocol violations terminate the process, even during guard drop.
//! `try_install_fatal_policy` configures both blocking locks, not SpinLock.
//! Normal contention and allocation failures are not fatal.
#![no_std]

#[cfg(target_has_atomic = "8")]
mod spin;

#[cfg(all(
    feature = "parking-mutex",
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
mod mutex;

#[cfg(target_has_atomic = "8")]
pub use spin::SpinLock;

#[cfg(all(
    feature = "parking-mutex",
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
pub use {
    allocx_lock::{
        AlreadyInstalled, FatalInfo, FatalLock, FatalOperation, FatalPlatform, FatalPolicy,
        FatalResult, FatalSlot, try_install_fatal_policy,
    },
    mutex::{FairMutex, Mutex, MutexGuard},
};

#[cfg(all(
    feature = "parking-mutex",
    not(all(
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
    ))
))]
compile_error!("allocx-sync parking-mutex is unsupported on this target");
