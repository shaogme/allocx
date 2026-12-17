#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![doc = include_str!("../README.md")]

#[cfg(test)]
extern crate std;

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
#[cfg(all(not(miri), any(target_arch = "x86_64", target_arch = "x86")))]
mod x86;

pub use engine::{
    Backend, CountByte, Engine, EqualBytes, FindByte, FindU32, InitError, LengthMismatch, Mode,
    Operation, Policy, Reason, Selection, Skipped, Unavailable, Unit, XorInto,
};
pub use lanes::{Block16, Mask4, Mask16, Masks3, Needles3, U8x16, U32x4};
