//! Bounded x86-64 observations; no process-wide ISA authorization or cache.

mod local;
#[cfg(target_os = "windows")]
mod windows;

pub use local::Local;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub use local::{Glibc, GlibcLeaf};

#[cfg(target_os = "windows")]
pub use windows::{ProcessorFeature, VersionFailure, VersionNumbers, Windows};
