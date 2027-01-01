//! A bounded, segmented bump allocator with checked, nested scope rollback.
//!
//! Choose [`Bump`] for logical release only, [`TailResize`] for continuous
//! growth or [`TailReclaim`] to additionally reuse the latest block on release.
//! Only a single candidate is remembered, never restored across a scope
//! boundary. A missed resize uses a disjoint replacement, not an error retry.
//! Reset requires that no blocks remain live, including forgotten owners.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

mod arena;
mod policy;
mod scope;
mod state;
mod support;

pub use arena::Arena;
pub use policy::{Bump, TailPolicy, TailReclaim, TailResize};
pub use scope::Scope;
pub use support::{ArenaInitError, ArenaResetError, ScopeOutcome};

#[cfg(feature = "inspect-ext")]
pub use support::diag;
