use core::sync::atomic::{AtomicUsize, Ordering};

use crate::node::{MAX_HEIGHT, NodePtr};

static NODE_ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static NODE_RELEASES: AtomicUsize = AtomicUsize::new(0);
static LEAF_SPLITS: AtomicUsize = AtomicUsize::new(0);
static INTERNAL_SPLITS: AtomicUsize = AtomicUsize::new(0);
static BORROWS: AtomicUsize = AtomicUsize::new(0);
static MERGES: AtomicUsize = AtomicUsize::new(0);
static COMPARISONS: AtomicUsize = AtomicUsize::new(0);

/// Cumulative B+ tree structure and operation counts for a diagnostics run.
pub struct BPlusDiagnosticsSnapshot {
    /// Successfully allocated leaf and internal nodes.
    pub node_allocations: usize,
    /// Released leaf and internal nodes.
    pub node_releases: usize,
    /// Leaf split operations.
    pub leaf_splits: usize,
    /// Internal node split operations.
    pub internal_splits: usize,
    /// Sibling redistributions during deletion repair.
    pub borrows: usize,
    /// Sibling merges during deletion repair.
    pub merges: usize,
    /// Key comparisons performed by B+ tree search and range construction.
    pub comparisons: usize,
}

/// Per-tree occupancy and height data collected by a diagnostics build.
pub struct BPlusTreeStructure {
    /// Number of live leaf and internal nodes.
    pub node_count: usize,
    /// Number of live leaf nodes.
    pub leaf_count: usize,
    /// Number of live internal nodes.
    pub internal_count: usize,
    /// Number of entries stored across leaves.
    pub entries: usize,
    /// Tree height, with a leaf root at height zero.
    pub height: usize,
    /// Minimum number of entries in any leaf.
    pub min_leaf_entries: usize,
    /// Maximum number of entries in any leaf.
    pub max_leaf_entries: usize,
    /// Total available leaf slots across live leaves.
    pub leaf_capacity: usize,
    /// Minimum number of children in any internal node.
    pub min_internal_children: usize,
    /// Maximum number of children in any internal node.
    pub max_internal_children: usize,
    /// Number of live child edges across internal nodes.
    pub internal_child_count: usize,
    /// Total stable child capacity across live internal nodes.
    pub internal_child_capacity: usize,
}

struct StructureAccumulator {
    node_count: usize,
    leaf_count: usize,
    internal_count: usize,
    entries: usize,
    min_leaf_entries: usize,
    max_leaf_entries: usize,
    leaf_capacity: usize,
    min_internal_children: usize,
    max_internal_children: usize,
    internal_child_count: usize,
    internal_child_capacity: usize,
}

/// Resets process-wide B+ tree diagnostic counters.
pub struct BPlusDiagnostics;

impl BPlusDiagnostics {
    /// Clears allocation, mutation, and comparison counts before an isolated profile.
    pub fn reset() {
        NODE_ALLOCATIONS.store(0, Ordering::Relaxed);
        NODE_RELEASES.store(0, Ordering::Relaxed);
        LEAF_SPLITS.store(0, Ordering::Relaxed);
        INTERNAL_SPLITS.store(0, Ordering::Relaxed);
        BORROWS.store(0, Ordering::Relaxed);
        MERGES.store(0, Ordering::Relaxed);
        COMPARISONS.store(0, Ordering::Relaxed);
    }

    /// Reads cumulative B+ tree counters since the last reset.
    pub fn snapshot() -> BPlusDiagnosticsSnapshot {
        BPlusDiagnosticsSnapshot {
            node_allocations: NODE_ALLOCATIONS.load(Ordering::Relaxed),
            node_releases: NODE_RELEASES.load(Ordering::Relaxed),
            leaf_splits: LEAF_SPLITS.load(Ordering::Relaxed),
            internal_splits: INTERNAL_SPLITS.load(Ordering::Relaxed),
            borrows: BORROWS.load(Ordering::Relaxed),
            merges: MERGES.load(Ordering::Relaxed),
            comparisons: COMPARISONS.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn record_node_allocation() {
        NODE_ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_node_release() {
        NODE_RELEASES.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_leaf_split() {
        LEAF_SPLITS.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_internal_split() {
        INTERNAL_SPLITS.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_borrow() {
        BORROWS.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_merge() {
        MERGES.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_comparison() {
        COMPARISONS.fetch_add(1, Ordering::Relaxed);
    }
}

impl StructureAccumulator {
    fn new() -> Self {
        Self {
            node_count: 0,
            leaf_count: 0,
            internal_count: 0,
            entries: 0,
            min_leaf_entries: usize::MAX,
            max_leaf_entries: 0,
            leaf_capacity: 0,
            min_internal_children: usize::MAX,
            max_internal_children: 0,
            internal_child_count: 0,
            internal_child_capacity: 0,
        }
    }

    fn visit<K, V>(&mut self, node: NodePtr<K, V>, depth: usize) {
        if depth > MAX_HEIGHT {
            return;
        }
        self.node_count += 1;
        if let Some(leaf) = node.leaf() {
            let len = leaf.len();
            self.leaf_count += 1;
            self.entries += len;
            self.min_leaf_entries = self.min_leaf_entries.min(len);
            self.max_leaf_entries = self.max_leaf_entries.max(len);
            self.leaf_capacity += leaf.capacity();
        } else if let Some(internal) = node.internal() {
            let children = internal.len() + 1;
            self.internal_count += 1;
            self.internal_child_count += children;
            self.min_internal_children = self.min_internal_children.min(children);
            self.max_internal_children = self.max_internal_children.max(children);
            self.internal_child_capacity += internal.child_capacity();
            for index in 0..children {
                if let Some(child) = internal.child(index) {
                    self.visit(child, depth + 1);
                }
            }
        }
    }

    fn finish(self, height: usize) -> BPlusTreeStructure {
        BPlusTreeStructure {
            node_count: self.node_count,
            leaf_count: self.leaf_count,
            internal_count: self.internal_count,
            entries: self.entries,
            height,
            min_leaf_entries: if self.leaf_count == 0 {
                0
            } else {
                self.min_leaf_entries
            },
            max_leaf_entries: self.max_leaf_entries,
            leaf_capacity: self.leaf_capacity,
            min_internal_children: if self.internal_count == 0 {
                0
            } else {
                self.min_internal_children
            },
            max_internal_children: self.max_internal_children,
            internal_child_count: self.internal_child_count,
            internal_child_capacity: self.internal_child_capacity,
        }
    }
}

impl BPlusDiagnostics {
    pub(crate) fn measure_tree<K, V>(
        root: Option<NodePtr<K, V>>,
        height: usize,
    ) -> BPlusTreeStructure {
        let mut accumulator = StructureAccumulator::new();
        if let Some(root) = root {
            accumulator.visit(root, 0);
        }
        accumulator.finish(height)
    }
}
