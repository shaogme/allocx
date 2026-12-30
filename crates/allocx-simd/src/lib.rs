#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![doc = include_str!("../README.md")]

#[cfg(test)]
extern crate std;

mod capabilities;
mod detect;
mod engine;
mod lanes;
#[cfg(all(
    not(miri),
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
mod neon;
#[cfg(any(
    all(test, not(miri), target_arch = "x86_64"),
    all(
        feature = "runtime-dispatch",
        not(miri),
        target_arch = "x86_64",
        target_pointer_width = "64",
        target_endian = "little",
        target_abi = "",
        target_has_atomic = "32",
        target_os = "windows",
        target_vendor = "pc",
        any(target_env = "msvc", target_env = "gnu")
    )
))]
mod win_kernels;
#[cfg(all(not(miri), any(target_arch = "x86_64", target_arch = "x86")))]
mod x86;

pub use capabilities::{Capabilities, KernelClass};
pub use detect::{BuildOnlyReason, HostProbe, InitError, InitOutcome, InitSource, InitStatus};
pub use engine::{
    Backend, CountByte, Engine, EqualBytes, FindByte, FindU32, LengthMismatch, Mode, Operation,
    Policy, Reason, Selection, Skipped, Unavailable, Unit, XorInto,
};
pub use lanes::{Block16, Mask4, Mask16, Masks3, Needles3, U8x16, U32x4};
