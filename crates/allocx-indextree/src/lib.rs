//! Ordered forests in a caller-selected allocation domain.
//!
//! Nodes own values, not other nodes. Links are table-relative generational
//! keys, so moving a subtree never moves its values or changes its keys.
//!
//! With the optional `serde` feature, `snapshot_v1()` writes ordered
//! preorder (depth, payload) pairs. `ForestSeed::with_tag_in(a)` recreates the forest
//! with fresh destination keys, bounded by optional node and depth limits. The format
//! contains neither parent pointers nor process-local IDs.
#![no_std]
#![forbid(unsafe_code)]

mod forest;
#[cfg(feature = "serde")]
mod snapshot;
#[cfg(feature = "serde")]
pub use snapshot::{ForestSeed, ForestSnapshot};

pub use allocx_core::{
    ExactOnly, ReserveError,
    typed::{GrantPolicy, Growth, ReservePolicy},
};

pub use self::forest::{
    Ancestors, DefaultTag, EditError, Event, Events, Forest, InsertError, InsertErrorKind,
    MissingNode, NodeId, NodeRef, NodeRole, Position, Preorder, RootEntries, Siblings,
};
