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
pub use vm_source::{
    PageState, ReclaimError, ReclaimReport, VM_BACKEND_DOMAIN, VmCloseError, VmError, VmInitError,
    VmOperation, VmPlacement, VmPlacementError, VmPlacementKind, VmPlacementQueryError, VmSource,
};
