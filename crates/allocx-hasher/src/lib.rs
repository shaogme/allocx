//! Hashing policies separate from table probing. All builders are explicitly seeded.
//! Use the trusted-input builders only for trusted data. On std, prefer
//! `RandomState` when storing untrusted keys.
#![no_std]

#[cfg(all(feature = "ahash", feature = "simd", target_arch = "x86_64"))]
mod aes;
#[cfg(feature = "ahash")]
mod ah;
#[cfg(target_pointer_width = "64")]
mod batch;
mod builders;
mod bytes;

pub use builders::{FoldBuild, SeedError, Sip13Build, Sip24Build, Stream};
pub use bytes::{Xxh3Backend, Xxh3Bytes};

#[cfg(target_pointer_width = "64")]
pub use batch::{BatchError, Fx2Backend, Fx2Batch};
#[cfg(target_pointer_width = "64")]
pub use builders::Fx2Build;

#[cfg(feature = "ahash")]
pub use ah::{AHashPortable, AHashPortableBuild};

#[cfg(all(feature = "ahash", feature = "simd", target_arch = "x86_64"))]
pub use aes::{AHashAes, AHashAesBuild};
