//! Allocator-aware B-tree maps and sets with fallible mutation and ordered iteration.
//! Allocation-failure conveniences such as `collect` require the opt-in `panic-api` feature.
//! Nodes are allocated from the caller-supplied domain; no global allocator is used.
//!
//! Keep the caller's allocator and recover both inputs on allocation failure:
//!
//! ```
//! use allocx_btree::{BTreeMap, Entry};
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
//! ```
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(test)]
extern crate std;

mod build;
#[cfg(feature = "diagnostics")]
mod diagnostics;
mod entry;
mod filter;
mod iter;
mod map;
mod merge;
mod node;
mod ops;
mod search;
mod set;
mod storage;

pub use self::{
    build::{SortedBuildCause, SortedBuildError},
    entry::{Entry, OccupiedEntry, TryEntryError, VacantEntry},
    filter::ExtractIf,
    iter::{IntoIter, Iter, IterMut, Keys, Range, RangeMut, Values, ValuesMut},
    map::{
        BTreeMap, InsertOutcome, RangeError, TreeInsertError,
        TryFromIterError as MapTryFromIterError, TryFromIterErrorParts as MapTryFromIterErrorParts,
    },
    set::{
        BTreeSet, SetExtractIf, SetInsertError, SetInsertOutcome, SetIntoIter, SetIter,
        SetOperation, SetRange, TryFromIterError as SetTryFromIterError,
        TryFromIterErrorParts as SetTryFromIterErrorParts,
    },
};

#[cfg(feature = "diagnostics")]
pub use diagnostics::{BTreeDiagnostics, BTreeMutationCounts, BTreeSearchStep, BTreeStructure};
