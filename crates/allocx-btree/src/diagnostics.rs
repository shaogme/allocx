use core::sync::atomic::{AtomicUsize, Ordering};

use crate::node::{MAX_CHILDREN, MAX_KEYS, NodePtr};

static SPLITS: AtomicUsize = AtomicUsize::new(0);
static BORROWS: AtomicUsize = AtomicUsize::new(0);
static MERGES: AtomicUsize = AtomicUsize::new(0);

/// One physical node visited by a diagnostic point lookup. The root has depth zero.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BTreeSearchStep {
    /// Edge distance from the root.
    pub depth: usize,
    /// Initialized key count in this node.
    pub entries: usize,
    /// Matching key index, or lower-bound gap (a child edge on internal misses).
    pub slot: usize,
    /// Whether this node is a leaf.
    pub leaf: bool,
    /// Whether comparison stopped on an equal key.
    pub found: bool,
}

/// A snapshot of structural changes made by allocator-aware B-tree mutations.
pub struct BTreeMutationCounts {
    /// Number of node split operations.
    pub splits: usize,
    /// Number of sibling rotations that repaired underflow.
    pub borrows: usize,
    /// Number of sibling merge operations that repaired underflow.
    pub merges: usize,
}

/// Resets and reads process-wide B-tree mutation counters for diagnostic runs.
pub struct BTreeDiagnostics;

impl BTreeDiagnostics {
    /// Resets counters before one isolated diagnostic workload.
    pub fn reset() {
        SPLITS.store(0, Ordering::Relaxed);
        BORROWS.store(0, Ordering::Relaxed);
        MERGES.store(0, Ordering::Relaxed);
    }

    /// Returns the structural mutation counts since the last reset.
    pub fn snapshot() -> BTreeMutationCounts {
        BTreeMutationCounts {
            splits: SPLITS.load(Ordering::Relaxed),
            borrows: BORROWS.load(Ordering::Relaxed),
            merges: MERGES.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn record_split() {
        SPLITS.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_borrow() {
        BORROWS.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_merge() {
        MERGES.fetch_add(1, Ordering::Relaxed);
    }
}

/// Per-tree counts. Unlike a B+ tree, both leaves and internal nodes own entries.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BTreeStructure {
    /// Total live nodes.
    pub node_count: usize,
    /// Live leaves.
    pub leaf_count: usize,
    /// Live internal nodes.
    pub internal_count: usize,
    /// Total initialized pairs across all nodes.
    pub entries: usize,
    /// Edge distance to a leaf, zero for an empty or single-node tree.
    pub height: usize,
    /// Entries in leaves only.
    pub leaf_entries: usize,
    /// Smallest leaf occupancy, zero when empty.
    pub min_leaf_entries: usize,
    /// Largest leaf occupancy.
    pub max_leaf_entries: usize,
    /// Combined leaf slot capacity.
    pub leaf_capacity: usize,
    /// Entries held by internal nodes.
    pub internal_entries: usize,
    /// Combined internal key/value slot capacity.
    pub internal_capacity: usize,
    /// Smallest internal child count, zero if there are no internal nodes.
    pub min_internal_children: usize,
    /// Largest internal child count.
    pub max_internal_children: usize,
    /// Number of owning child edges.
    pub internal_child_count: usize,
    /// Combined internal child capacity.
    pub internal_child_capacity: usize,
}

impl BTreeDiagnostics {
    pub(crate) fn measure_tree<K, V>(root: Option<NodePtr<K, V>>, height: usize) -> BTreeStructure {
        let mut counts = BTreeStructure {
            height,
            ..BTreeStructure::default()
        };
        if let Some(root) = root {
            Self::visit(root, &mut counts);
        }
        counts
    }

    // Only owning child edges are traversed. Recursion is bounded by MAX_HEIGHT.
    fn visit<K, V>(node: NodePtr<K, V>, counts: &mut BTreeStructure) {
        let len = node.len();
        counts.entries += len;
        counts.node_count += 1;
        if node.is_leaf() {
            counts.min_leaf_entries = if counts.leaf_count == 0 {
                len
            } else {
                counts.min_leaf_entries.min(len)
            };
            counts.max_leaf_entries = counts.max_leaf_entries.max(len);
            counts.leaf_count += 1;
            counts.leaf_capacity += MAX_KEYS;
            counts.leaf_entries += len;
        } else {
            let children = len + 1;
            counts.min_internal_children = if counts.internal_count == 0 {
                children
            } else {
                counts.min_internal_children.min(children)
            };
            counts.max_internal_children = counts.max_internal_children.max(children);
            counts.internal_count += 1;
            counts.internal_child_count += children;
            counts.internal_child_capacity += MAX_CHILDREN;
            counts.internal_entries += len;
            counts.internal_capacity += MAX_KEYS;
            for index in 0..children {
                if let Some(child) = node.child(index) {
                    Self::visit(child, counts);
                }
            }
        }
    }
}
