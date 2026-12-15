//! Virtual memory reservations backed by caller-owned metadata.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod backend;

#[cfg(test)]
#[cfg(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod model;

#[cfg(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod protocol;

#[cfg(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
mod vm_source;

#[cfg(any(
    all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "windows", target_arch = "x86_64")
))]
pub use {
    protocol::{
        ActivationError, CommitBounds, PageState, ReclaimError, ReclaimReport, VM_BACKEND_DOMAIN,
        VmError, VmOperation, VmPlacement, VmPlacementError, VmPlacementKind,
        VmPlacementQueryError,
    },
    vm_source::{VmCloseError, VmInitError, VmSource},
};
