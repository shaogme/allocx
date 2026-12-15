//! Fallible hash collections with an explicit hash builder and allocator.
//!
//! The default algorithm is grouped open addressing ([`Swiss`]). The optional
//! `tpht-chained` backend uses tiny links over full integer keys and can fall back
//! to scanning the pool. It is experimental, **not** a compressed-key format.
//! Neither implementation chooses a hash function or an entropy source. For
//! untrusted keys supply a collision-resistant, secretly seeded builder.
//! [`HashMap::try_from_iter_in`] and [`HashSet::try_from_iter_in`] use
//! the selected builder type's `Default` once. Neither that choice nor
//! `panic-api` collection implies any particular randomness or security.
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

mod backend;
mod entry;
#[cfg(test)]
mod invariants;
mod iter;
mod map;
mod set;
mod storage;
mod swiss;
#[cfg(feature = "tpht-chained")]
mod tpht;

pub use self::{
    backend::{Backend, Swiss},
    entry::{Entry, OccupiedEntry, TryEntryError, VacantEntry},
    iter::{IntoIter, Iter, IterMut, Keys, Values, ValuesMut},
    map::{ExtractIf, HashMap, InsertOutcome, MapInsertError, MapTryFromIterError},
    set::{
        HashSet, SetExtractIf, SetInsertError, SetInsertOutcome, SetIntoIter, SetIter,
        SetTryFromIterError,
    },
    storage::DuplicateHit,
};

#[cfg(feature = "diagnostics")]
pub use backend::{Diagnostics, Probe};

#[cfg(feature = "tpht-chained")]
pub use backend::{ChainedMap, ChainedSet, TphtChained};

#[cfg(all(feature = "tpht-chained", feature = "diagnostics"))]
pub use backend::ChainedConfig;
