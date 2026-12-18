//! Strict sorted construction reserves a complete geometry before taking a single
//! input. A reserved internal header describes *only* the owning child prefix;
//! keys and separators are never observed by the rollback traversal.

use crate::{
    backend::{Root, Shape},
    plus::{
        node::{
            BoundaryRef, LeafPtr, MAX_HEIGHT, MAX_INTERNAL_CHILDREN, MAX_LEAF_ENTRIES, NodeEdge,
            NodeKind, NodePtr, ReservedNode,
        },
        storage::TreeStorage,
    },
};
use allocx_core::{Release, ReserveError};

#[derive(Clone, Copy, Default)]
struct Share {
    base: usize,
    extra: usize,
}

pub(crate) struct Built<K, V> {
    pub(crate) root: Option<NodeEdge<K, V>>,
    pub(crate) height: usize,
}

pub struct Forest<'a, K, V, A: Release> {
    root: Option<NodeEdge<K, V>>,
    allocator: &'a A,
    height: usize,
    leaves: Share,
}

impl Share {
    fn new(units: usize, nodes: usize) -> Self {
        Self {
            base: units / nodes,
            extra: units % nodes,
        }
    }

    fn take(&mut self) -> usize {
        let wide = usize::from(self.extra != 0);
        self.extra -= wide;
        self.base + wide
    }
}

impl<'a, K, V, A: Release> Forest<'a, K, V, A> {
    pub(crate) fn reserve(allocator: &'a A, len: usize) -> Result<Self, ReserveError> {
        if len == 0 {
            return Ok(Self {
                root: None,
                allocator,
                height: 0,
                leaves: Share::default(),
            });
        }
        let leaves = len.div_ceil(MAX_LEAF_ENTRIES);
        let leaf_entries = len;
        let mut layers = [Share::default(); MAX_HEIGHT];
        let mut height = 0;
        let mut width = leaves;
        let mut bytes = leaves
            .checked_mul(ReservedNode::<K, V, A>::bytes(NodeKind::Leaf))
            .ok_or(ReserveError::CapacityOverflow)?;
        while width > 1 {
            let parents = width.div_ceil(MAX_INTERNAL_CHILDREN);
            let request = parents
                .checked_mul(ReservedNode::<K, V, A>::bytes(NodeKind::Internal))
                .ok_or(ReserveError::CapacityOverflow)?;
            bytes = bytes
                .checked_add(request)
                .ok_or(ReserveError::CapacityOverflow)?;
            *layers
                .get_mut(height)
                .ok_or(ReserveError::CapacityOverflow)? = Share::new(width, parents);
            height += 1;
            width = parents;
        }
        let mut result = Self::reserve_level(allocator, &mut layers[..height])?;
        result.leaves = Share::new(leaf_entries, leaves);
        Ok(result)
    }

    // Bounded by MAX_HEIGHT. Only the first child needs special treatment:
    // until it is present, a zero header cannot describe an internal node.
    fn reserve_level(allocator: &'a A, layers: &mut [Share]) -> Result<Self, ReserveError> {
        let mut tree = Self {
            root: None,
            allocator,
            height: layers.len(),
            leaves: Share::default(),
        };
        let Some((level, below)) = layers.split_last_mut() else {
            tree.root = Some(ReservedNode::try_new(allocator, NodeKind::Leaf)?.into_node());
            return Ok(tree);
        };
        let children = level.take();
        let shell = ReservedNode::try_new(allocator, NodeKind::Internal)?;
        let mut first = Self::reserve_level(allocator, below)?;
        let root = shell.node();
        let internal = root.internal().ok_or(ReserveError::CapacityOverflow)?;
        if let Err(edge) =
            internal.write_child(0, first.root.take().ok_or(ReserveError::CapacityOverflow)?)
        {
            first.root = Some(edge);
            return Err(ReserveError::CapacityOverflow);
        }
        tree.root = Some(shell.into_node());
        for index in 1..children {
            let mut child = Self::reserve_level(allocator, below)?;
            if let Err(edge) = internal.write_child(
                index,
                child.root.take().ok_or(ReserveError::CapacityOverflow)?,
            ) {
                child.root = Some(edge);
                return Err(ReserveError::CapacityOverflow);
            }
            internal.set_len(index);
        }
        Ok(tree)
    }

    // The only producers are verified slots, an exact split count and
    // a checked merge plan. No fallible resource operation or user callback
    // can occur here. Keep bounds/shape guards for internal invariant
    // violations rather than publishing a node with uninitialized entries.
    pub(crate) fn fill(
        mut self,
        mut next: impl FnMut() -> Option<(K, V)>,
    ) -> Result<Built<K, V>, ReserveError> {
        if let Some(root) = self.root.as_ref().map(NodeEdge::view) {
            Self::fill_node(root, &mut self.leaves, &mut None, &mut next)
                .ok_or(ReserveError::CapacityOverflow)?;
        }
        Ok(Built {
            root: self.root.take(),
            height: self.height,
        })
    }

    fn fill_node(
        node: NodePtr<K, V>,
        leaves: &mut Share,
        previous: &mut Option<LeafPtr<K, V>>,
        next: &mut impl FnMut() -> Option<(K, V)>,
    ) -> Option<LeafPtr<K, V>> {
        if let Some(leaf) = node.leaf() {
            for _ in 0..leaves.take() {
                let (key, value) = next()?;
                // SAFETY: Each fresh leaf gets its balanced share (at most
                // MAX_LEAF_ENTRIES) exactly once, in increasing slot order.
                unsafe { leaf.append_clone_entry(key, value) };
            }
            leaf.finish_clone();
            leaf.set_previous(*previous);
            if let Some(left) = previous.replace(leaf) {
                left.set_next(Some(leaf));
            }
            return Some(leaf);
        }
        let parent = node.internal()?;
        let first = Self::fill_node(parent.child(0)?, leaves, previous, next)?;
        for index in 1..=parent.len() {
            let child = parent.child(index)?;
            let start = Self::fill_node(child, leaves, previous, next)?;
            // SAFETY: Every child has at least one populated leaf; this
            // reference points into the new tree and never owns its key.
            let boundary = unsafe { BoundaryRef::from_leaf(start) };
            if !parent.write_boundary(index - 1, boundary) {
                return None;
            }
        }
        Some(first)
    }
}

impl<K, V, A: Release> Drop for Forest<'_, K, V, A> {
    fn drop(&mut self) {
        if let Some(root) = self.root.take() {
            TreeStorage::release_shells(self.allocator, root);
        }
    }
}

impl<K, V, A: Release> Shape<K, V, NodeEdge<K, V>> for Forest<'_, K, V, A> {
    fn fill(
        self,
        len: usize,
        next: impl FnMut() -> Option<(K, V)>,
    ) -> Result<Root<NodeEdge<K, V>>, ReserveError> {
        let Built { root, height } = self.fill(next)?;
        Ok(Root::new(root, len, height))
    }
}
