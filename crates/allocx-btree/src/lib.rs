//! Fallible ordered maps and sets backed by caller-allocated nodes.
//!
//! [`BTreeMap`] and [`BTreeSet`] select the [`BPlus`] backend by default. Use
//! [`Classic`] as the last type parameter to select the classic B tree. Both
//! can be used in one program without a dynamic tag or hidden allocator.
//!
//! ```
//! use allocx_btree::{BTreeMap, Classic, Entry};
//! use allocx_core::Release;
//!
//! fn add<A: Release>(map: &mut BTreeMap<u32, u32, A>, key: u32) -> Result<(), u32> {
//!     match map.try_entry(key).map_err(|error| error.into_key())? {
//!         Entry::Occupied(mut entry) => *entry.get_mut() += 1,
//!         Entry::Vacant(entry) => {
//!             entry.try_insert(1).map_err(|error| error.into_inputs().0)?;
//!         }
//!     }
//!     Ok(())
//! }
//!
//! fn classic<A: Release>(allocator: A) -> BTreeMap<u32, u32, A, Classic> {
//!     BTreeMap::with_backend_in(allocator)
//! }
//! ```
//!
//! Allocation-failure conveniences such as `collect` require `panic-api`.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(test)]
extern crate std;

#[cfg(feature = "serde")]
mod serde_impl;

mod backend;
mod classic;
mod entry;
mod iter;
mod map;
mod merge;
mod plus;
mod run;
mod set;

#[cfg(feature = "serde")]
pub use serde_impl::{BTreeMapDeserializeSeed, BTreeSetDeserializeSeed};

pub use self::{
    backend::Backend,
    classic::Classic,
    entry::{Entry, OccupiedEntry, TryEntryError, VacantEntry},
    iter::{ExtractIf, IntoIter, Iter, IterMut, Keys, Range, RangeMut, Values, ValuesMut},
    map::{
        BTreeMap, InsertOutcome, MapTryFromIterError, MapTryFromIterErrorParts, RangeError,
        SortedBuildCause, SortedBuildError, TreeInsertError,
    },
    plus::{BPlus, KeyWindow, WindowEdges},
    run::RunEditError,
    set::{
        BTreeSet, SetExtractIf, SetInsertError, SetInsertOutcome, SetIntoIter, SetIter,
        SetOperation, SetRange, SetTryFromIterError, SetTryFromIterErrorParts,
    },
};

#[cfg(feature = "diagnostics")]
pub use self::{
    backend::{InternalPayload, TreeStructure},
    classic::{BTreeDiagnostics, BTreeMutationCounts, BTreeSearchStep},
    plus::{BPlusDiagnostics, BPlusDiagnosticsSnapshot},
};
