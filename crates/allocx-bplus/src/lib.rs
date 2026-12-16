//! Allocator-aware B+ tree maps and sets with fallible mutation.
//! Entries live in caller-allocated leaves; internal boundaries are non-owning references.
//! Allocation-failure convenience APIs that can panic are available only with `panic-api`.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(test)]
extern crate std;

mod build;
mod iter;
mod map;
mod merge;
mod node;
mod ops;
mod prepared_insertion;
mod search;
mod set;
mod storage;
mod tree_editor;

#[cfg(feature = "diagnostics")]
mod diagnostics;

pub use self::{
    build::{SortedBuildCause, SortedBuildError},
    iter::{IntoIter, Iter, IterMut, Keys, Range, RangeMut, Values, ValuesMut},
    map::{
        BPlusTreeMap, Entry, ExtractIf, InsertOutcome, OccupiedEntry, RangeError, TreeInsertError,
        TryEntryError, TryFromIterError as MapTryFromIterError,
        TryFromIterErrorParts as MapTryFromIterErrorParts, VacantEntry,
    },
    set::{
        BPlusTreeSet, SetExtractIf, SetInsertError, SetInsertOutcome, SetIntoIter, SetIter,
        SetOperation, SetRange, TryFromIterError as SetTryFromIterError,
        TryFromIterErrorParts as SetTryFromIterErrorParts,
    },
};

#[cfg(feature = "diagnostics")]
pub use diagnostics::{BPlusDiagnostics, BPlusDiagnosticsSnapshot, BPlusTreeStructure};
