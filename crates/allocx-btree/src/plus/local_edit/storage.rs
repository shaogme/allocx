use core::ops::Range;

use allocx_core::Release;

use crate::{
    plus::node::{
        BoundaryRef, Geometry, InternalPtr, LeafPtr, NodeEdge, NodeKind, NodePtr, ReservedNode,
    },
    run::RunEditError,
};

// At most left prefix + right suffix + three incoming pieces; an absorbed
// neighbor is included only if the original packing would be underfull.
// This gives at most three output nodes at each depth, including leaf level.
const WIDTH: usize = 3;
const MAX_SPARES: usize = (Geometry::max_path() + 1) * WIDTH + 1;

pub(super) struct Packing {
    total: usize,
    groups: usize,
}

pub(super) struct Spares<'a, K, V, A: Release> {
    nodes: [Option<ReservedNode<'a, K, V, A>>; MAX_SPARES],
    filled: usize,
    consumed: usize,
}

pub(super) struct Parts<K, V> {
    edges: [Option<NodeEdge<K, V>>; WIDTH],
    len: usize,
}

pub(super) struct LeafSpan<K, V> {
    leaf: LeafPtr<K, V>,
    remaining: usize,
    suffix: bool,
}

pub(super) struct ChildSpan<K, V> {
    parent: InternalPtr<K, V>,
    indices: Range<usize>,
}

impl Packing {
    pub(super) fn new(
        total: usize,
        max: usize,
        min: usize,
        whole: bool,
    ) -> Result<Self, RunEditError> {
        let groups = total.div_ceil(max);
        if groups > WIDTH || (groups > 0 && total / groups < min && !(whole && groups == 1)) {
            return Err(RunEditError::InvalidWindow);
        }
        Ok(Self { total, groups })
    }

    pub(super) const fn groups(&self) -> usize {
        self.groups
    }

    pub(super) fn size(&self, index: usize) -> usize {
        self.total / self.groups + usize::from(index < self.total % self.groups)
    }
}

impl<'a, K, V, A: Release> Spares<'a, K, V, A> {
    pub(super) const fn new() -> Self {
        Self {
            nodes: [const { None }; MAX_SPARES],
            filled: 0,
            consumed: 0,
        }
    }

    pub(super) fn reserve(
        &mut self,
        allocator: &'a A,
        kind: NodeKind,
        count: usize,
    ) -> Result<(), RunEditError> {
        for _ in 0..count {
            let slot = self
                .nodes
                .get_mut(self.filled)
                .ok_or(RunEditError::capacity_overflow())?;
            *slot = Some(ReservedNode::try_new(allocator, kind).map_err(RunEditError::Reserve)?);
            self.filled += 1;
        }
        Ok(())
    }

    pub(super) fn take(&mut self) -> NodeEdge<K, V> {
        let edge = self.nodes[self.consumed]
            .take()
            .expect("reserved edit node")
            .into_node();
        self.consumed += 1;
        edge
    }
}

impl<K, V> Parts<K, V> {
    pub(super) const fn new() -> Self {
        Self {
            edges: [const { None }; WIDTH],
            len: 0,
        }
    }

    pub(super) fn push(&mut self, edge: NodeEdge<K, V>) {
        self.edges[self.len] = Some(edge);
        self.len += 1;
    }

    pub(super) fn into_root(mut self) -> Option<NodeEdge<K, V>> {
        debug_assert!(self.len <= 1);
        self.edges[0].take()
    }

    pub(super) fn into_edges(self) -> [Option<NodeEdge<K, V>>; WIDTH] {
        self.edges
    }

    pub(super) fn parent(self, edge: NodeEdge<K, V>) -> Self {
        let count = self.len;
        Self::write_parent(&edge, &mut self.edges.into_iter().flatten(), count);
        let mut output = Self::new();
        output.push(edge);
        output
    }

    pub(super) fn write_parent(
        edge: &NodeEdge<K, V>,
        children: &mut impl Iterator<Item = NodeEdge<K, V>>,
        count: usize,
    ) {
        let parent = edge.view().internal().expect("reserved internal node");
        for index in 0..count {
            let child = children.next().expect("planned child transfer");
            if index != 0 {
                let leaf = Self::minimum_leaf(child.view());
                // SAFETY: The child has already been built. The minimum leaf
                // owns a live first key. It cannot move in this commit again.
                let boundary = unsafe { BoundaryRef::from_leaf(leaf) };
                // SAFETY: Only a pre-reserved internal node is written; the
                // packed child count fits its boundary directory.
                unsafe { parent.write_boundary_unchecked(index - 1, boundary) };
            }
            // SAFETY: Each destination is a different empty reserved slot.
            unsafe { parent.write_child_unchecked(index, child) };
        }
        parent.set_len(count - 1);
    }

    fn minimum_leaf(mut node: NodePtr<K, V>) -> LeafPtr<K, V> {
        while let Some(parent) = node.internal() {
            node = parent.child(0).expect("complete child subtree");
        }
        node.leaf().expect("complete leaf subtree")
    }
}

impl<K, V> LeafSpan<K, V> {
    pub(super) const fn prefix(leaf: LeafPtr<K, V>, remaining: usize) -> Self {
        Self {
            leaf,
            remaining,
            suffix: false,
        }
    }

    pub(super) const fn suffix(leaf: LeafPtr<K, V>, remaining: usize) -> Self {
        Self {
            leaf,
            remaining,
            suffix: true,
        }
    }

    pub(super) fn transfer(spans: &mut [Option<Self>; 2], target: LeafPtr<K, V>) -> bool {
        for span in spans.iter_mut().flatten() {
            if span.remaining != 0 {
                let index = if span.suffix {
                    span.leaf.len() - span.remaining
                } else {
                    0
                };
                // SAFETY: These disjoint prefix/suffix spans were selected
                // from initialized entries. Source length and remaining suffix
                // both shrink per move. Destinations are fresh leaves with room.
                unsafe { span.leaf.move_entry_to(index, target, target.len()) };
                span.remaining -= 1;
                return true;
            }
        }
        false
    }
}

impl<K, V> ChildSpan<K, V> {
    pub(super) const fn new(parent: InternalPtr<K, V>, indices: Range<usize>) -> Self {
        Self { parent, indices }
    }

    pub(super) fn take(self) -> impl Iterator<Item = NodeEdge<K, V>> {
        // These spans are disjoint. Removing an owning edge leaves its slot
        // empty, not shifted, in the unpublished retirement hierarchy.
        self.indices
            .map(move |i| self.parent.take_child(i).expect("planned owning edge"))
    }
}
