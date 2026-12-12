//! Target-selected, allocation-free raw parking mutexes.
//!
//! `RawMutex` uses a LIFO waiter stack and permits barging. `FifoRawMutex` uses
//! FIFO queue order and direct handoff. Both are exported only for Linux x86_64,
//! Linux aarch64, Android aarch64, and Windows x86_64 when pointer-width and
//! 32-bit atomics are available. Linux and Android use the process-private futex
//! syscall ABI. Windows uses `WaitOnAddress` and `WakeByAddressSingle` (Windows 8
//! / Server 2012 or newer). Other targets build this crate without exporting a
//! lock implementation.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(test)]
extern crate std;

#[cfg(all(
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
mod raw_mutex_backend;

#[cfg(all(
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
mod raw_mutex;

#[cfg(all(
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
mod fifo_raw_mutex;

#[cfg(all(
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
pub use raw_mutex::RawMutex;

#[cfg(all(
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
pub use fifo_raw_mutex::FifoRawMutex;

#[cfg(all(
    feature = "bench-instrumentation",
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
pub use raw_mutex_backend::BenchmarkCounters;
