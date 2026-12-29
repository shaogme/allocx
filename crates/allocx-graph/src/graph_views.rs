use core::fmt::{self, Debug, Formatter};

use allocx_slotmap::DefaultTag;

use super::interface::{EdgeId, NodeId};

/// A shared view of an edge, with endpoints in their stored roles. Equality
/// compares the key, stored endpoint roles and weight, not just edge identity.
pub struct EdgeRef<'a, E, Tag = DefaultTag> {
    id: EdgeId<Tag>,
    nodes: [NodeId<Tag>; 2],
    weight: &'a E,
}

/// An exclusive borrow of an edge weight; its key and endpoints cannot be edited.
pub struct EdgeMut<'a, E, Tag = DefaultTag> {
    id: EdgeId<Tag>,
    nodes: [NodeId<Tag>; 2],
    weight: &'a mut E,
}

/// A moved edge with its now-invalid key and its historical endpoint roles.
pub struct RemovedEdge<E, Tag = DefaultTag> {
    /// Invalidated key of this physical edge.
    pub id: EdgeId<Tag>,
    /// Endpoints in stored order, including two equal IDs for a self-loop.
    pub endpoints: [NodeId<Tag>; 2],
    /// The original owned edge weight.
    pub weight: E,
}

impl<'a, E, Tag> EdgeRef<'a, E, Tag> {
    pub(super) const fn new(id: EdgeId<Tag>, nodes: [NodeId<Tag>; 2], weight: &'a E) -> Self {
        Self { id, nodes, weight }
    }

    pub(super) fn incident_neighbor(&self, node: NodeId<Tag>) -> NodeId<Tag> {
        if self.nodes[0] == node {
            self.nodes[1]
        } else {
            self.nodes[0]
        }
    }

    /// Returns the edge's stable key.
    pub const fn id(&self) -> EdgeId<Tag> {
        self.id
    }

    /// Returns the stored endpoint pair.
    pub const fn endpoints(&self) -> [NodeId<Tag>; 2] {
        self.nodes
    }

    /// Borrows the edge weight.
    pub const fn weight(&self) -> &'a E {
        self.weight
    }

    /// Obtains the opposite endpoint, or None if neither matches.
    /// A loop's opposite endpoint is the same node.
    pub fn other(&self, node: NodeId<Tag>) -> Option<NodeId<Tag>> {
        if self.nodes[0] == node {
            Some(self.nodes[1])
        } else if self.nodes[1] == node {
            Some(self.nodes[0])
        } else {
            None
        }
    }
}

impl<E, Tag> Copy for EdgeRef<'_, E, Tag> {}

impl<E, Tag> Clone for EdgeRef<'_, E, Tag> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<E: Debug, Tag> Debug for EdgeRef<'_, E, Tag> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("EdgeRef")
            .field("id", &self.id)
            .field("endpoints", &self.nodes)
            .field("weight", self.weight)
            .finish()
    }
}

impl<E: PartialEq, Tag> PartialEq for EdgeRef<'_, E, Tag> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.nodes == other.nodes && self.weight == other.weight
    }
}

impl<E: Eq, Tag> Eq for EdgeRef<'_, E, Tag> {}

impl<'a, E, Tag> EdgeMut<'a, E, Tag> {
    pub(super) const fn new(id: EdgeId<Tag>, nodes: [NodeId<Tag>; 2], weight: &'a mut E) -> Self {
        Self { id, nodes, weight }
    }

    /// Current edge key.
    pub const fn id(&self) -> EdgeId<Tag> {
        self.id
    }

    /// Endpoints in stored roles; returned by value.
    pub const fn endpoints(&self) -> [NodeId<Tag>; 2] {
        self.nodes
    }

    /// Releases the view, leaving the weight exclusively borrowed.
    pub const fn into_weight(self) -> &'a mut E {
        self.weight
    }
}
