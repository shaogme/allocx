//! Explicit, per-instance bridges between allocx and Rust 1.100 allocation APIs.
//!
//! Import via [FromAllocator] or [FromGlobalAlloc]. To export a complete
//! endpoint to e.g. `Vec::new_in`, use [StdOps] and [LocalStdBridge].
//! These adapters install no global allocator, link no implicit heap and
//! do not make arbitrary endpoints non-unwinding or safe to share.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

mod export;
mod import;
mod tickets;

pub use export::{LocalStdBridge, StdOps, StdView};
pub use import::{AllocateOnly, FromAllocator, FromGlobalAlloc, RUST_BACKEND_DOMAIN, WithRelease};
