//! Ordered, fallible hash collections with an explicit allocator and hash builder.
//!
//! A key and its value have one owner in the dense order. The separate hash
//! directory stores integer ranks, not pointers. Lookup by key differs from
//! lookup by rank, even when the key itself is a `usize`. A rank is a current
//! position, not a stable handle.
//!
//! ```
//! use allocx_core::{Release, ReserveError};
//! use allocx_indexmap::IndexMap;
//! use core::hash::BuildHasher;
//!
//! fn example<A: Release, S: BuildHasher>(a: A, s: S) -> Result<(), ReserveError> {
//!     let mut m = IndexMap::with_hasher_in(s, a);
//!     m.try_insert(9_u32, "first").map_err(|e| e.error())?;
//!     m.try_insert(3, "second").map_err(|e| e.error())?;
//!     assert_eq!(m.get(&3), Some(&"second"));
//!     assert_eq!(m.get_at(0), Some((&9, &"first")));
//!     assert_eq!(m.shift_remove_at(0), Some((9, "first")));
//!     assert_eq!(m.rank_of(&3), Some(0));
//!     Ok(())
//! }
//! ```
//!
//! The builder is provided by the caller; use an appropriately seeded one
//! for untrusted keys. Keys and borrowed forms must hash and compare
//! consistently. Changing a stored key's equality or hash via interior
//! mutability is a logic error, not a premise for memory safety.
//!
//! A refused reserve keeps both existing backing records and their
//! insertion capacity. Only the entry block may accept extra authorized
//! bytes, capped by the directory's usable ranks; retirement always
//! uses each block's own exact request. If tombstones alone exhaust the
//! directory's insertion guarantee, it can rebuild in place without a new
//! directory. A caller can also schedule this maintenance with
//! [`IndexMap::compact_tombstones`] after a deletion phase.
//!
//! With `serde`, maps encode a **sequence of pairs in rank order**, not a
//! map object; sets encode a sequence of keys. Decoding seeds supply fresh
//! allocator and builder handles. By default duplicates preserve the first
//! key/rank and the last map value; a strict seed can reject duplicates.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(test)]
extern crate std;

mod directory;
mod drain;
mod entry;
mod iter;
mod map;
mod query;
#[cfg(feature = "serde")]
mod serde_impl;
mod set;
mod store;

#[cfg(feature = "serde")]
pub use serde_impl::{IndexMapDeserializeSeed, IndexSetDeserializeSeed};

pub use allocx_core::{
    ExactOnly, PushError, ReserveError,
    typed::{GrantPolicy, Growth, ReservePolicy},
};

pub use self::{
    drain::Drain,
    entry::{Entry, OccupiedEntry, VacantEntry},
    iter::{IntoIter, Iter, IterMut, Keys, Values, ValuesMut},
    map::{IndexMap, InsertOutcome, MapBuildError, RankError, StorageStats},
    query::{Equivalent, RangeError, Ranked},
    set::{IndexSet, SetBuildError, SetInsertOutcome, SetIntoIter, SetIter},
};
