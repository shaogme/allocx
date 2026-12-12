//! Allocator-aware B-tree maps and sets with fallible mutation and borrowed iteration.
//! Nodes are allocated from the caller-supplied domain; no global allocator is used.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(test)]
extern crate std;

mod iter;
mod map;
mod node;
mod ops;
mod search;
mod set;

#[cfg(feature = "diagnostics")]
pub use map::{BTreeDiagnostics, BTreeMutationCounts};

pub use self::{
    iter::{Iter, IterMut, Range},
    map::{BTreeMap, InsertOutcome, RangeError, TreeInsertError},
    set::{BTreeSet, SetInsertError, SetInsertOutcome, SetIter, SetRange},
};
