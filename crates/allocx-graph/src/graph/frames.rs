use crate::{EdgeId, NodeId};

mod sealed {
    pub trait Sealed {}
}

/// Representation chosen once by the sealed direction, never per edge.
pub trait Framing {
    /// Opaque representation of the pending neighbors of a discovered node.
    type Frame<Tag>;

    /// Starts a frame at the two known, validated list heads.
    fn frame<Tag>(node: NodeId<Tag>, heads: [Option<EdgeId<Tag>>; 2]) -> Self::Frame<Tag>;

    /// Advances one validated adjacency link in direction-specific order.
    fn step<Tag>(
        frame: &mut Self::Frame<Tag>,
        link: impl FnMut(EdgeId<Tag>, usize) -> (Option<EdgeId<Tag>>, NodeId<Tag>),
    ) -> Option<NodeId<Tag>>;
}

/// Selects an orientation. Only the built-in orientations implement this trait.
pub trait Direction: sealed::Sealed + Framing {
    /// Whether matching and traversal follow the stored source-to-target direction.
    const DIRECTED: bool;
}

/// The source and target of an edge are distinct roles.
pub enum Directed {}

/// Its two endpoint roles describe storage, not a traversal direction.
pub enum Undirected {}

/// Resumable positions in the outgoing and incoming roles of one node.
pub struct Both<Tag> {
    node: NodeId<Tag>,
    next: [Option<EdgeId<Tag>>; 2],
}

impl<Tag> Both<Tag> {
    const fn new(node: NodeId<Tag>, next: [Option<EdgeId<Tag>>; 2]) -> Self {
        Self { node, next }
    }
}

impl Framing for Directed {
    type Frame<Tag> = Option<EdgeId<Tag>>;

    #[inline]
    fn frame<Tag>(_: NodeId<Tag>, heads: [Option<EdgeId<Tag>>; 2]) -> Self::Frame<Tag> {
        heads[0]
    }

    #[inline]
    fn step<Tag>(
        next: &mut Self::Frame<Tag>,
        mut link: impl FnMut(EdgeId<Tag>, usize) -> (Option<EdgeId<Tag>>, NodeId<Tag>),
    ) -> Option<NodeId<Tag>> {
        let (following, target) = link((*next)?, 0);
        *next = following;
        Some(target)
    }
}

impl Framing for Undirected {
    type Frame<Tag> = Both<Tag>;

    #[inline]
    fn frame<Tag>(node: NodeId<Tag>, next: [Option<EdgeId<Tag>>; 2]) -> Self::Frame<Tag> {
        Both::new(node, next)
    }

    #[inline]
    fn step<Tag>(
        at: &mut Self::Frame<Tag>,
        mut link: impl FnMut(EdgeId<Tag>, usize) -> (Option<EdgeId<Tag>>, NodeId<Tag>),
    ) -> Option<NodeId<Tag>> {
        for (role, next) in at.next.iter_mut().enumerate() {
            while let Some(id) = *next {
                let (following, other) = link(id, role);
                *next = following;
                if role == 0 || other != at.node {
                    return Some(other);
                }
            }
        }
        None
    }
}

impl sealed::Sealed for Directed {}

impl sealed::Sealed for Undirected {}

impl Direction for Directed {
    const DIRECTED: bool = true;
}

impl Direction for Undirected {
    const DIRECTED: bool = false;
}
