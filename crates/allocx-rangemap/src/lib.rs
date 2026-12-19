//! Finite half-open, normalized intervals in the caller's allocation domain.
//! Adjacent equivalent values coalesce. Queries borrow endpoints and never clone.
//! Complex edits rebuild the tree transactionally; a returned error preserves the mapping.
#![no_std]
#![forbid(unsafe_code)]

mod map;
#[cfg(feature = "serde")]
mod serde_impl;
mod set;

#[cfg(feature = "serde")]
pub use serde_impl::{RangeMapDeserializeSeed, RangeSetDeserializeSeed};

pub use self::{
    map::{EditCause, EditError, Gaps, InvalidBounds, Overlapping, RangeMap, SegmentRef},
    set::RangeSet,
};
