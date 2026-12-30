use core::{
    convert::Infallible,
    error::Error,
    fmt::{self, Debug, Display, Formatter},
    hash::{Hash, Hasher},
};

use allocx_core::ReserveError;
use allocx_slotmap::{DefaultTag, SlotKey};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicCause, Role};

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
    /// A continuation must first exhaust the active walk segment.
    SegmentActive,
    /// The selected visited storage could not prepare for this graph.
    Visited(ReserveError),
    /// The queue or stack could not cover the graph's live nodes.
    Frontier(ReserveError),
}

#[cfg(feature = "panic-api")]
impl<E> DescribePanic for LinkError<E> {
    fn panic_cause(&self) -> PanicCause {
        match self.kind {
            LinkErrorKind::InvalidSource => PanicCause::missing(Role::Source),
            LinkErrorKind::InvalidTarget => PanicCause::missing(Role::Target),
            LinkErrorKind::Reserve(error) => PanicCause::reserve(error),
        }
    }
}

impl<E> LinkError<E> {
    pub(super) const fn new(kind: LinkErrorKind, weight: E) -> Self {
        Self { kind, weight }
    }

    /// Reason for refusal.
    pub const fn kind(&self) -> LinkErrorKind {
        self.kind
    }

    /// Borrows the rejected weight, without consuming the error.
    pub const fn as_value(&self) -> &E {
        &self.weight
    }

    /// Recovers the original edge weight.
    pub fn into_value(self) -> E {
        self.weight
    }
}

impl Display for LinkErrorKind {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSource => f.write_str("source node is not live"),
            Self::InvalidTarget => f.write_str("target node is not live"),
            Self::Reserve(error) => write!(f, "could not reserve edge slot: {error}"),
        }
    }
}

impl Error for LinkErrorKind {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Reserve(error) => Some(error),
            _ => None,
        }
    }
}

impl<E> Debug for LinkError<E> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkError")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl<E> Display for LinkError<E> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.kind, f)
    }
}

impl<E> Error for LinkError<E> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.kind.source()
    }
}

impl Display for TakeNodeError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidNode => "node is not live",
            Self::HasEdges => "node still has incident edges",
        })
    }
}

impl Error for TakeNodeError {}

impl Display for ExtractNodeError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidNode => f.write_str("node is not live"),
            Self::Reserve(error) => write!(f, "could not reserve edge output: {error}"),
        }
    }
}

impl Error for ExtractNodeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Reserve(error) => Some(error),
            Self::InvalidNode => None,
        }
    }
}

impl Display for TraversalError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidStart => f.write_str("traversal start is not live"),
            Self::SegmentActive => f.write_str("traversal segment is still active"),
            Self::Visited(error) => write!(f, "could not reserve visited storage: {error}"),
            Self::Frontier(error) => write!(f, "could not reserve traversal frontier: {error}"),
        }
    }
}

impl Error for TraversalError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Visited(error) | Self::Frontier(error) => Some(error),
            Self::InvalidStart | Self::SegmentActive => None,
        }
    }
}
