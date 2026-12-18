//! The unnameable `Engine` supertrait seals the choice of physical tree.

mod engine;

pub use self::engine::Engine;

use allocx_core::ReserveError;

pub struct Root<E> {
    node: Option<E>,
    len: usize,
    height: usize,
}

pub struct State<E, A> {
    root: Root<E>,
    allocator: A,
}

pub(crate) struct Edit<'a, E, A> {
    pub(crate) node: &'a mut Option<E>,
    pub(crate) len: &'a mut usize,
    pub(crate) height: &'a mut usize,
    pub(crate) allocator: &'a A,
}

#[cfg(feature = "diagnostics")]
/// Counts of pairs and their slots in classic internal nodes.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct InternalPayload {
    /// Number of initialized internal pairs.
    pub entries: usize,
    /// Total internal pair capacity.
    pub capacity: usize,
}

#[cfg(feature = "diagnostics")]
/// Occupancy of live nodes. Counts are collected for one tree.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TreeStructure {
    /// Total live nodes.
    pub node_count: usize,
    /// Number of live leaves.
    pub leaf_count: usize,
    /// Number of live internal nodes.
    pub internal_count: usize,
    /// Logical pairs in all nodes; excludes non-owning separators.
    pub entries: usize,
    /// Distance from the root to a leaf, zero for an empty or single-node tree.
    pub height: usize,
    /// Entries in leaves only.
    pub leaf_entries: usize,
    /// Smallest leaf occupancy, zero when empty.
    pub min_leaf_entries: usize,
    /// Largest leaf occupancy.
    pub max_leaf_entries: usize,
    /// Combined leaf slot capacity.
    pub leaf_capacity: usize,
    /// Internal payload only for engines that actually store pairs there.
    pub internal_payload: Option<InternalPayload>,
    /// Smallest internal child count, zero without internal nodes.
    pub min_internal_children: usize,
    /// Largest internal child count.
    pub max_internal_children: usize,
    /// Combined number of owning child edges.
    pub internal_child_count: usize,
    /// Combined child edge capacity.
    pub internal_child_capacity: usize,
}

pub trait Shape<K, V, E> {
    fn fill(
        self,
        len: usize,
        next: impl FnMut() -> Option<(K, V)>,
    ) -> Result<Root<E>, ReserveError>;
}

pub trait Detached<K, V> {
    fn take(&mut self) -> Option<(K, V)>;
}

/// Selects a built-in ordered-tree representation at compile time.
///
/// This trait is sealed. Use [`crate::BPlus`] or [`crate::Classic`].
pub trait Backend: Engine {}

pub(crate) type TreeState<K, V, A, B> = State<<B as Engine>::Edge<K, V>, A>;

impl<E> Root<E> {
    pub(crate) const fn empty() -> Self {
        Self::new(None, 0, 0)
    }

    pub(crate) const fn new(node: Option<E>, len: usize, height: usize) -> Self {
        Self { node, len, height }
    }

    pub(crate) const fn node(&self) -> Option<&E> {
        self.node.as_ref()
    }

    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    pub(crate) const fn height(&self) -> usize {
        self.height
    }

    pub(crate) fn into_node(self) -> Option<E> {
        self.node
    }
}

impl<E, A> State<E, A> {
    pub(crate) const fn new(root: Root<E>, allocator: A) -> Self {
        Self { root, allocator }
    }

    pub(crate) const fn root(&self) -> &Root<E> {
        &self.root
    }

    pub(crate) const fn len(&self) -> usize {
        self.root.len
    }

    pub(crate) const fn allocator(&self) -> &A {
        &self.allocator
    }

    pub(crate) fn edit(&mut self) -> Edit<'_, E, A> {
        Edit {
            node: &mut self.root.node,
            len: &mut self.root.len,
            height: &mut self.root.height,
            allocator: &self.allocator,
        }
    }

    pub(crate) fn rebuild(&mut self) -> (&A, &mut Root<E>) {
        (&self.allocator, &mut self.root)
    }
}
