//! Ordered forests in a caller-selected allocation domain.
//!
//! Nodes own values, not other nodes. Links are table-relative generational
//! keys, so moving a subtree never moves its values or changes its keys.
#![no_std]
#![forbid(unsafe_code)]

mod forest;

pub use allocx_core::{
    ExactOnly, ReserveError,
    typed::{GrantPolicy, Growth, ReservePolicy},
};

pub use self::forest::{
    Ancestors, DefaultTag, EditError, Event, Events, Forest, InsertError, InsertErrorKind,
    MissingNode, NodeId, NodeRef, NodeRole, Position, Preorder, RootEntries, Siblings,
};
