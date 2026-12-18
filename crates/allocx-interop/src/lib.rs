//! Explicit, per-instance bridges between allocx and Rust 1.100 allocation APIs.
//!
//! Import via [FromAllocator] or [FromGlobalAlloc]. To export a complete
//! endpoint to e.g. `Vec::new_in`, use [StdOps] and [LocalStdBridge].
//! These adapters install no global allocator, link no implicit heap and
//! do not make arbitrary endpoints non-unwinding or safe to share.
//!
//! Hosted consumers can use standard collections with an already certified
//! endpoint. Certification covers the actual endpoint; Rust's allocator
//! traits alone do not imply that retirement needs no allocation.
//!
//! ```
//! use allocx_core::Release;
//! use allocx_interop::{LocalStdBridge, StdOps};
//!
//! fn with_buffer<E: Release>(ops: StdOps<E>) {
//!     let root = LocalStdBridge::<_, 2>::exact(ops);
//!     let mut values = Vec::new_in(root.allocator());
//!     values.try_reserve(3).expect("reserve");
//!     values.push(42);
//!     let boxed = Box::new_in(7, root.allocator());
//!     assert_eq!((values[0], *boxed), (42, 7));
//!     drop((values, boxed));
//!     assert!(root.try_unbind().is_ok());
//! }
//! ```
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

mod export;
mod import;
mod tickets;

pub use export::{LocalStdBridge, StdOps, StdView};
pub use import::{AllocateOnly, FromAllocator, FromGlobalAlloc, RUST_BACKEND_DOMAIN, WithRelease};
