//! Fallible hash collections with an explicit hash builder and allocator.
//!
//! The default algorithm is grouped open addressing ([`Swiss`]). The optional
//! `tpht-chained` backend uses tiny links over full integer keys and can fall back
//! to scanning the pool. It is experimental, **not** a compressed-key format.
//! Neither implementation chooses a hash function or an entropy source. For
//! untrusted keys supply a collision-resistant, secretly seeded builder.
//! [`TryFromIterIn`](allocx_core::TryFromIterIn) constructors for both collections use
//! the selected builder type's `Default` once. Neither that choice nor
//! `panic-api` collection implies any particular randomness or security.
//!
//! # Collecting and recovering a prefix
//!
//! Import `allocx_core::TryFromIterIn` to use `try_from_iter_in` with a
//! default builder. For an explicit builder, replace the former
//! `try_from_iter_with_hasher_in` or `try_from_iter_with_budget_in` with
//! `with_hasher_in` or `with_budget_in` followed by `try_extend`. The caller
//! keeps the prefix (including any live charges) and the iterator. Only the
//! rejected item and its error travel back across the call.
//!
//! ```
//! use allocx_core::{Release, ReserveError};
//! use allocx_hash::HashSet;
//! use core::hash::BuildHasher;
//!
//! fn build<A: Release, S: BuildHasher>(allocator: A, builder: S) {
//!     let mut set = HashSet::<u32, _, _>::with_hasher_in(builder, allocator);
//!     let mut tail = [1, 2, 3].into_iter();
//!     if let Err(rejected) = set.try_extend(&mut tail) {
//!         let reason: ReserveError = rejected.error();
//!         let first_missing = rejected.into_value();
//!         assert_eq!(set.len() + 1 + tail.len(), 3);
//!         assert!(!set.contains(&first_missing));
//!     }
//! }
//! ```
//!
//! A successful reserve covers that many consecutive fresh insertions without
//! another allocation by the table. Rebuilding is synchronous and holds the old
//! block, a new block and (unless empty) a separate array of destination slots.
//! Each live element needs two temporary bytes for up to 65,536 target slots,
//! four for up to 2³² slots, otherwise a word. This is based on physical slots,
//! not length, capacity or the number of chain heads. The array is released at
//! commit; its allocation can fail even when both main blocks fit.
//! Iteration order is unspecified; traversal may scan the entire pool.
//!
//! # Rebuild budgets
//!
//! [`HashMap::with_budget_in`] and [`HashSet::with_budget_in`] bind a
//! [`Rebuild`](allocx_core::Rebuild) port for the table's lifetime. This is
//! independent of any budget on the allocator. Before replacing an existing
//! block, the table reserves the full additional requests (new block + index)
//! as transient bytes and the new control region + index as metadata in one
//! admission. The first block has no predecessor: only metadata is charged.
//! Temporary reservations cover rollback and are returned after both temporary
//! allocations are released or transferred. The published control region
//! stays charged through clear and consuming iteration until the block is
//! actually returned. Alignment padding, allocator overhead and allocations
//! by callbacks are not control bytes.
//!
//! Cloning a metered table requires an explicit destination port. The ordinary
//! constructors and clone methods use the zero-sized [`Unmetered`](allocx_core::Unmetered)
//! policy; they neither bind an account nor copy a charge.
//!
//! ```
//! use allocx_core::{BudgetPort, Rebuild, Release, ReserveError};
//! use allocx_hash::{HashMap, Swiss};
//! use core::hash::BuildHasher;
//!
//! fn insert<A: Release, S: BuildHasher, P: BudgetPort<Rebuild>>(
//!     alloc: A, builder: S, port: P,
//! ) -> Result<(), ReserveError> {
//!     let mut table = HashMap::<u64, u64, _, _, Swiss, _>::with_budget_in(builder, alloc, port);
//!     table.try_insert(1, 2).map_err(|e| e.error())?;
//!     table.try_reserve(100)
//! }
//! ```
//!
//! # Ordinary use
//!
//! ```
//! use allocx_core::{Release, ReserveError};
//! use allocx_hash::{HashMap, InsertOutcome};
//! use core::hash::BuildHasher;
//!
//! fn counts<A: Release, S: BuildHasher>(alloc: A, builder: S) -> Result<(), ReserveError> {
//!     let mut m = HashMap::<&str, usize, _, _>::with_hasher_in(builder, alloc);
//!     m.try_reserve(2)?;
//!     let added = m.try_insert("hello", 1).map_err(|e| e.error())?;
//!     assert!(matches!(added, InsertOutcome::Inserted));
//!     assert_eq!(m.get("hello"), Some(&1));
//!     Ok(())
//! }
//! ```
//!
//! Equivalent keys and their borrowed forms must have matching hashes. Violating
//! this or changing a stored key's equality/hash is a logic error confined to the
//! collection, not a precondition for memory safety.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(test)]
extern crate std;

#[cfg(feature = "serde")]
mod serde_impl;

mod backend;
mod entry;
mod grouped;
#[cfg(test)]
mod invariants;
mod iter;
mod map;
#[cfg(feature = "inspect-ext")]
mod metrics;
mod plan;
mod set;
mod storage;
mod swiss;
#[cfg(feature = "tpht-chained")]
mod tpht;

#[cfg(feature = "serde")]
pub use serde_impl::{HashMapDeserializeSeed, HashSetDeserializeSeed};

#[doc(hidden)]
pub use grouped::ControlGroup16;

pub use self::{
    backend::{Backend, DuplicateHit, RebuildError, Swiss},
    entry::{Entry, OccupiedEntry, TryEntryError, VacantEntry},
    iter::{IntoIter, Iter, IterMut, Keys, Values, ValuesMut},
    map::{ExtractIf, HashMap, InsertOutcome, MapInsertError, MapTryFromIterError},
    set::{
        HashSet, SetExtractIf, SetInsertError, SetInsertOutcome, SetIntoIter, SetIter,
        SetTryFromIterError,
    },
};

#[cfg(feature = "diagnostics")]
pub use backend::{Diagnostics, Probe};

#[cfg(feature = "tpht-chained")]
pub use backend::{ChainedMap, ChainedSet, TphtChained};

#[cfg(all(feature = "tpht-chained", feature = "diagnostics"))]
pub use backend::ChainedConfig;

#[cfg(feature = "inspect-ext")]
pub use metrics::LookupSamples;

/// Hash metrics. Backend 0 is Swiss; 1 is Chained. Sampling describes a
/// batch of observed lookups, not every query over the table's lifetime.
#[cfg(feature = "inspect-ext")]
pub mod diag {
    pub use crate::metrics::{
        BACKEND, BACKING, CAPACITY, COMPLETED, DELETED, ELIGIBLE, HEADS, HELD_PEAK, HIT_CMP,
        HIT_GROUPS, HIT_SCAN, LEN, LONGEST, LookupSamples, MARKED, MISS_CMP, MISS_GROUPS,
        MISS_SCAN, PLACEMENTS, PLAN_PEAK, SAMPLED, SLOTS, SPILLS, STRIDE,
    };
}
