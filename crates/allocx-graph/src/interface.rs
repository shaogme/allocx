use core::{
    convert::Infallible,
    fmt::{self, Debug, Formatter},
    hash::{Hash, Hasher},
};

use allocx_core::ReserveError;
use allocx_slotmap::{DefaultTag, SlotKey};

pub(super) enum NodeTag<Tag> {
    #[doc(hidden)]
    _Tag(Infallible, Tag),
}

pub(super) enum EdgeTag<Tag> {
    #[doc(hidden)]
    _Tag(Infallible, Tag),
}

/// Identity of a node in its issuing graph, not of a storage address.
///
/// A different graph with the same tag can have the same slot and generation.
/// Use different tags where static separation between graph roles is needed.
///
/// ```compile_fail,E0308
/// use allocx_core::Release;
/// use allocx_graph::{DiGraph, EdgeId};
/// fn mix<A: Release, B: Release>(g: &DiGraph<(), (), A, B>, edge: EdgeId) {
///     let _ = g.node(edge);
/// }
/// ```
pub struct NodeId<Tag = DefaultTag> {
    key: SlotKey<NodeTag<Tag>>,
}

/// Identity of an edge in its issuing graph, distinct from a node ID.
///
/// Growth and unrelated removals do not invalidate this ID; removing the
/// edge does. A graph with the same tag is not a distinct key namespace.
pub struct EdgeId<Tag = DefaultTag> {
    key: SlotKey<EdgeTag<Tag>>,
}

macro_rules! key_impls {
    ($id:ident, $tag:ident) => {
        impl<Tag> $id<Tag> {
            pub(super) const fn from_key(key: SlotKey<$tag<Tag>>) -> Self {
                Self { key }
            }

            pub(super) const fn key(self) -> SlotKey<$tag<Tag>> {
                self.key
            }
        }

        impl<Tag> Copy for $id<Tag> {}

        impl<Tag> Clone for $id<Tag> {
            fn clone(&self) -> Self {
                *self
            }
        }

        impl<Tag> PartialEq for $id<Tag> {
            fn eq(&self, other: &Self) -> bool {
                self.key == other.key
            }
        }

        impl<Tag> Eq for $id<Tag> {}

        impl<Tag> Hash for $id<Tag> {
            fn hash<H: Hasher>(&self, state: &mut H) {
                self.key.hash(state);
            }
        }

        impl<Tag> Debug for $id<Tag> {
            fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
                f.debug_tuple(stringify!($id)).field(&self.key).finish()
            }
        }
    };
}

key_impls!(NodeId, NodeTag);
key_impls!(EdgeId, EdgeTag);

/// Why an edge could not be inserted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkErrorKind {
    /// The source key does not name a live node.
    InvalidSource,
    /// The target key does not name a live node.
    InvalidTarget,
    /// The edge table could not prepare a slot.
    Reserve(ReserveError),
}

/// A rejected edge preserves its original weight.
#[derive(Debug)]
pub struct LinkError<E> {
    kind: LinkErrorKind,
    weight: E,
}

/// Why a node could not be removed by the isolated-only operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TakeNodeError {
    /// The key does not name a live node.
    InvalidNode,
    /// At least one edge is still incident to the node.
    HasEdges,
}

/// Why a node and its incident edges could not be transferred.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExtractNodeError {
    /// The key does not name a live node.
    InvalidNode,
    /// The output could not prepare slots for all incident edges.
    Reserve(ReserveError),
}

/// Why a traversal did not start. The graph was not changed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TraversalError {
    /// The start key does not name a live node.
    InvalidStart,
    /// The visited bitmap could not cover the graph's slot span.
    Visited(ReserveError),
    /// The queue or stack could not cover the graph's live nodes.
    Frontier(ReserveError),
}

impl<E> LinkError<E> {
    pub(super) const fn new(kind: LinkErrorKind, weight: E) -> Self {
        Self { kind, weight }
    }

    /// Reason for refusal.
    pub const fn kind(&self) -> LinkErrorKind {
        self.kind
    }

    /// Recovers the original edge weight.
    pub fn into_value(self) -> E {
        self.weight
    }
}
