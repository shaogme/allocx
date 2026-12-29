mod build;
#[cfg(feature = "diagnostics")]
mod diagnostics;
mod handles;
mod iter;
mod key_window;
mod local_edit;
mod node;
mod ops;
mod prepared_insertion;
mod same_leaf;
mod search;
mod storage;
mod tree_editor;
mod window_paths;

pub use self::key_window::{KeyWindow, WindowEdges};

#[cfg(feature = "diagnostics")]
pub use self::diagnostics::{BPlusDiagnostics, BPlusDiagnosticsSnapshot};

use core::{borrow::Borrow, ops::RangeBounds};

use allocx_core::{Release, ReserveError};

use crate::{
    backend::{Backend, Engine, Root, State},
    entry::EntryResult,
    map::{InsertOutcome, RangeError, TreeInsertError},
};

use self::{
    build::Forest,
    handles::{Filter, Occupied, Vacant},
    iter::{Evacuation, Iter, IterMut, Range, RangeMut},
    node::{NodeEdge, NodePtr},
    search::TreeSearch,
    storage::TreeStorage,
    tree_editor::TreeEditor,
};

#[cfg(feature = "diagnostics")]
use crate::backend::TreeStructure;

/// The default B+ tree, with entries in leaves and non-owning internal separators.
pub struct BPlus;

type Storage<K, V, A> = State<NodeEdge<K, V>, A>;

impl Backend for BPlus {}

impl BPlus {
    fn view<K, V, A>(tree: &Storage<K, V, A>) -> Option<NodePtr<K, V>> {
        tree.root().node().map(NodeEdge::view)
    }

    #[inline]
    fn editor<K, V, A: Release>(tree: &mut Storage<K, V, A>) -> TreeEditor<'_, K, V, A> {
        let edit = tree.edit();
        TreeEditor::new(edit.allocator, edit.node, edit.len, edit.height)
    }
}

impl Engine for BPlus {
    type Edge<K, V> = NodeEdge<K, V>;
    type Iter<'a, K: 'a, V: 'a> = Iter<'a, K, V>;
    type IterMut<'a, K: 'a, V: 'a> = IterMut<'a, K, V>;
    type Range<'a, K: 'a, V: 'a> = Range<'a, K, V>;
    type RangeMut<'a, K: 'a, V: 'a> = RangeMut<'a, K, V>;
    type Occupied<'a, K: 'a, V: 'a, A: Release + 'a> = Occupied<'a, K, V, A>;
    type Vacant<'a, K: 'a, V: 'a, A: Release + 'a> = Vacant<'a, K, V, A>;
    type Filter<'a, K: 'a, V: 'a, A: Release + 'a> = Filter<'a, K, V, A>;
    type Forest<'a, K, V, A: Release + 'a> = Forest<'a, K, V, A>;
    type Evacuation<'a, K, V, A: Release + 'a> = Evacuation<'a, K, V, A>;

    const CLEAR_ON_EXHAUSTED_SKIP: bool = true;

    #[inline]
    fn get<'a, K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized>(
        tree: &'a Storage<K, V, A>,
        key: &Q,
    ) -> Option<&'a V> {
        let (node, index) = TreeSearch::find(Self::view(tree), key)?;
        // SAFETY: The search found an initialized value under the shared map borrow.
        Some(unsafe { &*node.value_pointer(index) })
    }

    #[inline]
    fn get_key<'a, K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized>(
        tree: &'a Storage<K, V, A>,
        key: &Q,
    ) -> Option<&'a K> {
        let (node, index) = TreeSearch::find(Self::view(tree), key)?;
        // SAFETY: The search found an initialized key under the shared map borrow.
        Some(unsafe { &*node.key_pointer(index) })
    }

    #[inline]
    fn get_key_value<'a, K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized>(
        tree: &'a Storage<K, V, A>,
        key: &Q,
    ) -> Option<(&'a K, &'a V)> {
        let (node, index) = TreeSearch::find(Self::view(tree), key)?;
        // SAFETY: The search found an initialized pair under the shared map borrow.
        Some(unsafe { (&*node.key_pointer(index), &*node.value_pointer(index)) })
    }

    #[inline]
    fn get_mut<'a, K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized>(
        tree: &'a mut Storage<K, V, A>,
        key: &Q,
    ) -> Option<&'a mut V> {
        let (node, index) = TreeSearch::find(Self::view(tree), key)?;
        // SAFETY: This map borrow excludes other access to the initialized slot.
        Some(unsafe { &mut *node.value_pointer(index) })
    }

    #[inline]
    fn contains<K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized>(
        tree: &Storage<K, V, A>,
        key: &Q,
    ) -> bool {
        TreeSearch::find(Self::view(tree), key).is_some()
    }

    #[inline]
    fn first<K, V, A: Release>(tree: &Storage<K, V, A>) -> Option<(&K, &V)> {
        let mut node = Self::view(tree)?;
        loop {
            if let Some(leaf) = node.leaf() {
                if leaf.len() == 0 {
                    return None;
                }
                let index = 0;
                // SAFETY: The selected end of the tree is an initialized leaf slot.
                return Some(unsafe { (&*leaf.key_pointer(index), &*leaf.value_pointer(index)) });
            }
            let internal = node.internal()?;
            node = internal.child(0)?;
        }
    }

    #[inline]
    fn last<K, V, A: Release>(tree: &Storage<K, V, A>) -> Option<(&K, &V)> {
        let mut node = Self::view(tree)?;
        loop {
            if let Some(leaf) = node.leaf() {
                let index = leaf.len().checked_sub(1)?;
                // SAFETY: The selected end of the tree is an initialized leaf slot.
                return Some(unsafe { (&*leaf.key_pointer(index), &*leaf.value_pointer(index)) });
            }
            let internal = node.internal()?;
            node = internal.child(internal.len())?;
        }
    }

    #[inline]
    fn pop_first<K, V, A: Release>(tree: &mut Storage<K, V, A>) -> Option<(K, V)> {
        Self::editor(tree).pop_first()
    }

    #[inline]
    fn pop_last<K, V, A: Release>(tree: &mut Storage<K, V, A>) -> Option<(K, V)> {
        Self::editor(tree).pop_last()
    }

    #[inline]
    fn iter<K, V>(root: &Root<NodeEdge<K, V>>) -> Self::Iter<'_, K, V> {
        Iter::new(root.node().map(NodeEdge::view), root.len())
    }

    #[inline]
    fn iter_mut<K, V, A: Release>(tree: &mut Storage<K, V, A>) -> Self::IterMut<'_, K, V> {
        IterMut::new(Self::view(tree), tree.len())
    }

    #[inline]
    fn range<K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized, R: RangeBounds<Q>>(
        tree: &Storage<K, V, A>,
        bounds: R,
    ) -> Result<Self::Range<'_, K, V>, RangeError> {
        Range::try_new(Self::view(tree), bounds)
    }

    #[inline]
    fn range_mut<K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized, R: RangeBounds<Q>>(
        tree: &mut Storage<K, V, A>,
        bounds: R,
    ) -> Result<Self::RangeMut<'_, K, V>, RangeError> {
        RangeMut::try_new(Self::view(tree), bounds)
    }

    #[inline]
    fn insert<K: Ord, V, A: Release>(
        tree: &mut Storage<K, V, A>,
        key: K,
        value: V,
    ) -> Result<InsertOutcome<K, V>, TreeInsertError<K, V>> {
        Self::editor(tree).try_insert(key, value)
    }

    #[inline]
    fn entry<K: Ord, V, A: Release>(
        tree: &mut Storage<K, V, A>,
        key: K,
    ) -> EntryResult<'_, K, V, A, Self> {
        Occupied::seek(tree, key)
    }

    #[inline]
    fn remove<K: Borrow<Q>, V, A: Release, Q: Ord + ?Sized>(
        tree: &mut Storage<K, V, A>,
        key: &Q,
    ) -> Option<(K, V)> {
        Self::editor(tree).remove_entry(key)
    }

    #[inline]
    fn filter<K, V, A: Release>(tree: &mut Storage<K, V, A>) -> Self::Filter<'_, K, V, A> {
        Filter::new(tree)
    }

    #[inline]
    fn clear<K, V, A: Release>(tree: &mut Storage<K, V, A>) {
        Self::editor(tree).clear();
    }

    fn clone_root<K: Clone, V: Clone, A: Release, A2: Release>(
        tree: &Storage<K, V, A>,
        dest: &A2,
    ) -> Result<Root<Self::Edge<K, V>>, ReserveError> {
        let root = Self::view(tree)
            .map(|root| TreeStorage::clone_subtree(dest, root))
            .transpose()?;
        Ok(Root::new(root, tree.len(), tree.root().height()))
    }

    fn reserve<K, V, A: Release>(
        allocator: &A,
        len: usize,
    ) -> Result<Self::Forest<'_, K, V, A>, ReserveError> {
        Forest::reserve(allocator, len)
    }

    fn detach<K, V, A: Release>(
        allocator: &A,
        root: Root<Self::Edge<K, V>>,
        len: usize,
    ) -> Self::Evacuation<'_, K, V, A> {
        Evacuation::detach(allocator, &mut root.into_node(), len)
    }

    #[cfg(feature = "diagnostics")]
    fn structure<K, V, A: Release>(tree: &Storage<K, V, A>) -> TreeStructure {
        BPlusDiagnostics::measure_tree(Self::view(tree), tree.root().height())
    }
}

#[cfg(test)]
mod tests {
    use super::BPlus;

    use std::{
        cmp::Ordering,
        collections::BTreeMap as OracleMap,
        mem::size_of,
        num::NonZeroUsize,
        ptr::{eq, from_ref},
        sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
        vec::Vec,
    };

    use allocx_core::{Release, ReserveError};
    use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

    use crate::{
        map::BTreeMap,
        plus::node::{Geometry, LeafPtr, NodePtr},
        set::BTreeSet,
    };

    #[cfg(feature = "diagnostics")]
    use crate::BPlusDiagnostics;

    static KEY_COMPARISONS: AtomicUsize = AtomicUsize::new(0);

    #[derive(Eq, PartialEq)]
    struct CountedKey(i32);

    impl Ord for CountedKey {
        fn cmp(&self, other: &Self) -> Ordering {
            let slot_reads = LeafPtr::<Self, ()>::payload_slot_reads();
            KEY_COMPARISONS.fetch_add(1, AtomicOrdering::Relaxed);
            let ordering = self.0.cmp(&other.0);
            assert_eq!(
                LeafPtr::<Self, ()>::payload_slot_reads(),
                slot_reads,
                "key comparisons must not read the payload-slot directory"
            );
            ordering
        }
    }

    impl PartialOrd for CountedKey {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    struct NodeSummary<K, V> {
        first: LeafPtr<K, V>,
        last: LeafPtr<K, V>,
        entries: usize,
        leaf_depth: usize,
    }

    fn allocator() -> ModelAllocator {
        match ModelAllocator::new(ModelConfig {
            region_bytes: 4_000_000,
            max_alignment: 64,
            max_metadata_records: if cfg!(miri) { 96 } else { 1_024 },
        }) {
            Ok(allocator) => allocator,
            Err(error) => panic!("model allocator setup failed: {error}"),
        }
    }

    fn verify_node<K: Ord, V>(
        node: NodePtr<K, V>,
        is_root: bool,
        depth: usize,
        visited: &mut Vec<NodePtr<K, V>>,
        leaves: &mut Vec<LeafPtr<K, V>>,
    ) -> Option<NodeSummary<K, V>> {
        if visited.iter().any(|seen| seen.ptr_eq(node)) {
            return None;
        }
        visited.push(node);

        if let Some(leaf) = node.leaf() {
            let len = leaf.len();
            if !leaf.payload_slots_are_valid()
                || len > Geometry::max_leaf_entries()
                || (is_root && len == 0)
                || (!is_root && len < Geometry::min_leaf_entries())
            {
                return None;
            }
            let mut index = 1;
            while index < len {
                // SAFETY: Both keys lie within the leaf's initialized prefix.
                let ordering =
                    unsafe { (&*leaf.key_pointer(index - 1)).cmp(&*leaf.key_pointer(index)) };
                if ordering != Ordering::Less {
                    return None;
                }
                index += 1;
            }
            leaves.push(leaf);
            return Some(NodeSummary {
                first: leaf,
                last: leaf,
                entries: len,
                leaf_depth: depth,
            });
        }

        let internal = node.internal()?;
        let len = internal.len();
        if len + 1 > Geometry::max_internal_children()
            || (is_root && len == 0)
            || (!is_root && len + 1 < Geometry::min_internal_children())
        {
            return None;
        }
        let child_count = len + 1;
        let mut first: Option<LeafPtr<K, V>> = None;
        let mut previous: Option<NodeSummary<K, V>> = None;
        let mut total = 0_usize;
        let mut leaf_depth: Option<usize> = None;
        let mut child_index = 0;
        while child_index < child_count {
            let child = internal.child(child_index)?;
            let child_summary = verify_node(child, false, depth + 1, visited, leaves)?;
            if let Some(expected_depth) = leaf_depth {
                if expected_depth != child_summary.leaf_depth {
                    return None;
                }
            } else {
                leaf_depth = Some(child_summary.leaf_depth);
            }
            if child_index > 0 {
                let boundary = internal.boundary(child_index - 1)?;
                if boundary.key_pointer() != child_summary.first.key_pointer(0) {
                    return None;
                }
                let previous_summary = previous?;
                // SAFETY: Each subtree has a non-empty, initialized edge leaf.
                let ordering = unsafe {
                    (&*previous_summary
                        .last
                        .key_pointer(previous_summary.last.len() - 1))
                        .cmp(&*child_summary.first.key_pointer(0))
                };
                if ordering != Ordering::Less {
                    return None;
                }
            } else {
                first = Some(child_summary.first);
            }
            total = total.checked_add(child_summary.entries)?;
            previous = Some(child_summary);
            child_index += 1;
        }
        Some(NodeSummary {
            first: first?,
            last: previous?.last,
            entries: total,
            leaf_depth: leaf_depth?,
        })
    }

    pub(super) struct Verification;

    impl Verification {
        pub(super) fn check<K: Ord, V, A: Release>(map: &BTreeMap<K, V, A>) {
            let mut visited = Vec::new();
            let mut leaves = Vec::new();
            let Some(root) = BPlus::view(map.test_state()) else {
                assert_eq!(map.len(), 0);
                assert_eq!(map.test_state().root().height(), 0);
                assert!(leaves.is_empty());
                return;
            };
            let summary = match verify_node(root, true, 0, &mut visited, &mut leaves) {
                Some(summary) => summary,
                None => panic!("B+ tree node invariants failed"),
            };
            assert_eq!(summary.entries, map.len());
            assert_eq!(summary.leaf_depth, map.test_state().root().height());
            assert!(same_leaf(summary.first.previous(), None));
            assert!(same_leaf(summary.last.next(), None));
            for (index, leaf) in leaves.iter().copied().enumerate() {
                let expected_previous = index
                    .checked_sub(1)
                    .and_then(|prior| leaves.get(prior).copied());
                let expected_next = leaves.get(index + 1).copied();
                assert!(same_leaf(leaf.previous(), expected_previous));
                assert!(same_leaf(leaf.next(), expected_next));
            }
        }
    }

    fn same_leaf<K, V>(left: Option<LeafPtr<K, V>>, right: Option<LeafPtr<K, V>>) -> bool {
        match (left, right) {
            (None, None) => true,
            (Some(left), Some(right)) => left.ptr_eq(right),
            _ => false,
        }
    }

    #[test]
    fn keyed_removal_reuses_parent_and_grandparent_separator_slots_until_underflow() {
        let mut map = BTreeMap::new_in(allocator());
        let mut set = BTreeSet::new_in(allocator());
        let mut oracle = OracleMap::new();
        // Ascending splits leave two minimum-sized internal nodes. Give their target
        // leaves one spare key each, and the next sibling two spare keys to lend from.
        let stride = 4 * Geometry::min_leaf_entries();
        let ancestor_min = stride * Geometry::min_internal_children();
        let sibling_min = ancestor_min + stride;
        let extras = [
            stride + 1,
            ancestor_min + 1,
            sibling_min + 1,
            sibling_min + 2,
        ];
        for key in (0..=Geometry::min_leaf_entries() * (Geometry::max_internal_children() + 1))
            .map(|i| 4 * i)
            .chain(extras)
        {
            assert!(map.try_insert(key, key * 7).is_ok());
            assert!(set.try_insert(key).is_ok());
            oracle.insert(key, key * 7);
        }
        assert_eq!(map.test_state().root().height(), 2);
        let root = BPlus::view(map.test_state())
            .and_then(NodePtr::internal)
            .expect("root");
        let left = root
            .child(0)
            .and_then(NodePtr::internal)
            .expect("left child");
        for (owner, first) in [(left, stride), (root, ancestor_min)] {
            let slot = owner.boundary(0).expect("separator").key_pointer();
            assert_eq!(
                map.get_key_value(&first).map(|(k, _)| from_ref(k)),
                Some(slot)
            );
            assert_eq!(map.remove_entry(&first), oracle.remove_entry(&first));
            assert_eq!(set.take(&first), Some(first));
            assert!(!map.contains_key(&first));
            assert!(!set.contains(&first));
            let next = first + 1;
            assert_eq!(
                map.get_key_value(&next).map(|(k, _)| from_ref(k)),
                Some(slot)
            );
            assert!(set.contains(&next));
            Verification::check(&map);
        }

        // Removing the minimum again must borrow from the right; one more removal
        // merges the siblings and collapses the root. Both still need the full path.
        for (first, height) in [(ancestor_min + 1, 2), (ancestor_min + 4, 1)] {
            assert_eq!(map.remove(&first), oracle.remove(&first));
            assert!(set.remove(&first));
            assert_eq!(map.test_state().root().height(), height);
            Verification::check(&map);
            assert!(map.iter().eq(oracle.iter()));
            assert!(set.iter().eq(oracle.keys()));
        }
    }

    #[test]
    fn structural_invariants_hold_through_splits_borrows_merges_and_root_collapse() {
        let mut map = BTreeMap::new_in(allocator());
        let mut oracle = OracleMap::new();
        // Every mutation traverses the entire tree in verify_map. Keep
        // multiple leaf splits and merges without the quadratic stress size.
        let len = if cfg!(miri) { 129 } else { 2_048 };
        let mut keys: Vec<i32> = (0..len).collect();
        let mut state = 0x84c1_6a2d_5b7e_390f_u64;
        for index in (1..keys.len()).rev() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            keys.swap(index, state as usize % (index + 1));
        }
        for key in keys.iter().copied() {
            assert!(map.try_insert(key, key.wrapping_mul(7)).is_ok());
            oracle.insert(key, key.wrapping_mul(7));
            Verification::check(&map);
        }
        for key in keys {
            assert_eq!(map.remove_entry(&key), oracle.remove_entry(&key));
            Verification::check(&map);
        }
        assert!(map.is_empty());
        Verification::check(&map);
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn diagnostics_report_nodes_mutations_comparisons_and_occupancy() {
        BPlusDiagnostics::reset();
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..5_000 {
            assert!(map.try_insert(key, key).is_ok());
        }
        for key in (0..5_000).step_by(3) {
            assert!(map.remove(&key).is_some());
        }
        let structure = map.diagnostic_structure();
        let counts = BPlusDiagnostics::snapshot();
        assert_eq!(structure.entries, map.len());
        assert_eq!(
            structure.node_count,
            structure.leaf_count + structure.internal_count
        );
        assert_eq!(structure.entries, 3_333);
        assert!(structure.leaf_count > 1);
        assert!(structure.min_leaf_entries >= Geometry::min_leaf_entries());
        assert!(structure.max_leaf_entries <= Geometry::max_leaf_entries());
        assert!(structure.min_internal_children >= 2);
        assert!(structure.internal_child_count >= structure.internal_count * 2);
        assert!(structure.internal_child_capacity >= structure.internal_count);
        assert!(counts.node_allocations >= structure.node_count);
        assert!(counts.node_releases > 0);
        assert!(counts.leaf_splits > 0);
        assert!(counts.internal_splits > 0);
        assert!(counts.borrows + counts.merges > 0);
        assert!(counts.comparisons > 0);
    }

    #[test]
    fn leaf_slot_directory_survives_split_redistribution_and_merge() {
        let mut map = BTreeMap::new_in(allocator());
        let mut oracle = OracleMap::new();
        for index in 0..Geometry::max_leaf_entries() {
            let key = index as i32 * 10;
            assert!(map.try_insert(key, key * 7).is_ok());
            oracle.insert(key, key * 7);
        }
        for _ in 0..Geometry::min_leaf_entries() {
            assert_eq!(map.pop_first(), oracle.pop_first());
        }
        for index in Geometry::max_leaf_entries()
            ..Geometry::max_leaf_entries() + Geometry::min_leaf_entries()
        {
            let key = index as i32 * 10;
            assert!(map.try_insert(key, key * 7).is_ok());
            oracle.insert(key, key * 7);
        }
        let Some(full_leaf) = BPlus::view(map.test_state()).and_then(NodePtr::leaf) else {
            panic!("the full tree must still be a leaf");
        };
        assert_eq!(full_leaf.len(), Geometry::max_leaf_entries());
        assert!(full_leaf.payload_slots_are_valid());
        let split_key = (Geometry::max_leaf_entries() + Geometry::min_leaf_entries()) as i32 * 10;
        assert!(map.try_insert(split_key, split_key * 7).is_ok());
        oracle.insert(split_key, split_key * 7);
        Verification::check(&map);
        assert_eq!(map.pop_first(), oracle.pop_first());
        assert_eq!(map.pop_first(), oracle.pop_first());
        Verification::check(&map);
        let Some(root) = BPlus::view(map.test_state()) else {
            panic!("the merged entries must remain in the map");
        };
        let Some(merged_leaf) = root.leaf() else {
            panic!("merging the root's children must collapse the root");
        };
        assert_eq!(merged_leaf.len(), Geometry::max_leaf_entries() - 1);
        assert_eq!(
            map.iter()
                .map(|(key, value)| (*key, *value))
                .collect::<Vec<_>>(),
            oracle.into_iter().collect::<Vec<_>>()
        );
        Verification::check(&map);
    }

    #[test]
    fn sorted_key_storage_is_contiguous_and_search_skips_payload_slots() {
        let mut map = BTreeMap::new_in(allocator());
        let mut set = BTreeSet::new_in(allocator());
        for key in 0..192 {
            assert!(map.try_insert(key, key * 7).is_ok());
            assert!(set.try_insert(key).is_ok());
        }

        let leaves = map.iter().map(|(key, _)| *key).collect::<Vec<_>>();
        assert_eq!(leaves, (0..192).collect::<Vec<_>>());
        for leaf in map_leaf_pointers(&map) {
            let base = leaf.key_pointer(0) as usize;
            for index in 1..leaf.len() {
                assert_eq!(
                    leaf.key_pointer(index) as usize,
                    base + index * size_of::<i32>()
                );
            }
        }

        LeafPtr::<i32, i32>::reset_payload_slot_reads();
        assert_eq!(map.get(&97), Some(&679));
        assert_eq!(LeafPtr::<i32, i32>::payload_slot_reads(), 1);

        LeafPtr::<i32, i32>::reset_payload_slot_reads();
        assert!(map.contains_key(&97));
        assert_eq!(LeafPtr::<i32, i32>::payload_slot_reads(), 0);

        LeafPtr::<i32, i32>::reset_payload_slot_reads();
        assert_eq!(map.get(&1_000), None);
        assert_eq!(LeafPtr::<i32, i32>::payload_slot_reads(), 0);

        LeafPtr::<i32, i32>::reset_payload_slot_reads();
        assert!(!map.contains_key(&1_000));
        assert_eq!(LeafPtr::<i32, i32>::payload_slot_reads(), 0);

        LeafPtr::<i32, ()>::reset_payload_slot_reads();
        assert!(set.contains(&97));
        assert_eq!(LeafPtr::<i32, ()>::payload_slot_reads(), 0);
        LeafPtr::<i32, ()>::reset_payload_slot_reads();
        assert!(!set.contains(&1_000));
        assert_eq!(LeafPtr::<i32, ()>::payload_slot_reads(), 0);
    }

    #[test]
    fn key_comparisons_do_not_read_payload_slots_and_map_misses_skip_them() {
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..192 {
            assert!(map.try_insert(CountedKey(key), key * 7).is_ok());
        }

        LeafPtr::<CountedKey, i32>::reset_payload_slot_reads();
        assert_eq!(map.get(&CountedKey(97)), Some(&679));
        assert_eq!(
            LeafPtr::<CountedKey, i32>::payload_slot_reads(),
            1,
            "a map hit reads one payload slot after searching"
        );

        LeafPtr::<CountedKey, i32>::reset_payload_slot_reads();
        assert_eq!(map.get(&CountedKey(1_000)), None);
        assert_eq!(LeafPtr::<CountedKey, i32>::payload_slot_reads(), 0);
    }

    fn map_leaf_pointers<K, V, A: Release>(map: &BTreeMap<K, V, A>) -> Vec<LeafPtr<K, V>> {
        let mut leaves = Vec::new();
        let Some(mut cursor) = BPlus::view(map.test_state()) else {
            return leaves;
        };
        while let Some(internal) = cursor.internal() {
            let Some(child) = internal.child(0) else {
                return leaves;
            };
            cursor = child;
        }
        let Some(mut leaf) = cursor.leaf() else {
            return leaves;
        };
        loop {
            leaves.push(leaf);
            let Some(next) = leaf.next() else {
                break;
            };
            leaf = next;
        }
        leaves
    }

    #[test]
    fn edge_path_search_short_circuits_outside_lookup_misses() {
        let test_allocator = match ModelAllocator::new(ModelConfig {
            region_bytes: 4_000_000,
            max_alignment: 64,
            max_metadata_records: if cfg!(miri) { 96 } else { 2_048 },
        }) {
            Ok(allocator) => allocator,
            Err(error) => panic!("model allocator setup failed: {error}"),
        };
        let mut map = BTreeMap::new_in(test_allocator);
        for value in (0..4_098).step_by(2) {
            assert!(map.try_insert(CountedKey(value), value).is_ok());
        }
        assert!(map.test_state().root().height() > 1);

        KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
        assert!(map.get(&CountedKey(-1)).is_none());
        let before_minimum = KEY_COMPARISONS.load(AtomicOrdering::Relaxed);
        KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
        assert!(map.get(&CountedKey(1)).is_none());
        let within_first_leaf = KEY_COMPARISONS.load(AtomicOrdering::Relaxed);
        assert!(before_minimum < within_first_leaf);

        KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
        assert!(map.get(&CountedKey(4_097)).is_none());
        let after_maximum = KEY_COMPARISONS.load(AtomicOrdering::Relaxed);
        KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
        assert!(map.get(&CountedKey(4_095)).is_none());
        let within_last_leaf = KEY_COMPARISONS.load(AtomicOrdering::Relaxed);
        assert!(after_maximum < within_last_leaf);

        assert!(map.try_insert(CountedKey(4_097), 4_097).is_ok());
        assert!(map.get(&CountedKey(4_097)).is_some());
    }

    #[test]
    fn sorted_slots_meet_each_occupancy_boundary() {
        let sizes: &[usize] = if cfg!(miri) {
            &[0, 1, 16, 65]
        } else {
            &[
                0, 1, 7, 8, 15, 16, 17, 31, 32, 33, 63, 64, 65, 255, 256, 257, 4031, 4032, 4033,
                4096,
            ]
        };
        for &len in sizes {
            let mut slots: Vec<_> = (0..len).map(|i| Some((2 * i, i))).collect();
            let Ok(mut map) = BTreeMap::try_from_sorted_slots_in(&mut slots, allocator()) else {
                panic!("valid sorted slots");
            };
            assert!(slots.iter().all(Option::is_none));
            Verification::check(&map);
            let mut width = len.div_ceil(64);
            let mut height = 0;
            while width > 1 {
                height += 1;
                width = width.div_ceil(63);
            }
            assert_eq!(map.test_state().root().height(), height);
            assert!(
                map.iter()
                    .map(|(&k, &v)| (k, v))
                    .eq((0..len).map(|i| (2 * i, i)))
            );
            assert!(map.try_insert(1, 100).is_ok());
            Verification::check(&map);
            assert_eq!(map.remove(&1), Some(100));
            Verification::check(&map);
            let mut remaining = len;
            while remaining != 0 {
                remaining -= 1;
                assert_eq!(map.pop_last(), Some((2 * remaining, remaining)));
            }
            Verification::check(&map);
        }
    }

    #[test]
    fn rebuild_failures_keep_roots_and_both_allocation_domains() {
        let n = if cfg!(miri) { 17 } else { 133 };
        let a = allocator();
        let b = allocator();
        // Fail (1) the left split, (2) the right split after preparing
        // the left, and (3) each plan/conflict/output request in append.
        for operation in 0..3 {
            let mut attempts = 0;
            for request in 1..=96 {
                let left = FaultInjectingAllocator::new(
                    &a,
                    NonZeroUsize::new(if operation == 1 { 0 } else { request }),
                );
                let right = FaultInjectingAllocator::new(
                    &b,
                    NonZeroUsize::new(if operation == 1 { request } else { 0 }),
                );
                let mut slots: Vec<_> = (0..n).map(|i| Some((i * 2, i))).collect();
                let Ok(mut map) = BTreeMap::try_from_sorted_slots_in(&mut slots, &left) else {
                    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
                    continue;
                };
                let mut slots: Vec<_> = (0..n).map(|i| Some((i * 3, -i))).collect();
                let Ok(mut other) = BTreeMap::try_from_sorted_slots_in(&mut slots, &b) else {
                    panic!("second tree")
                };
                let old = BPlus::view(map.test_state()).expect("source root");
                let second = BPlus::view(other.test_state()).expect("second root");
                let a_before = a.inspect_stats();
                let b_before = b.inspect_stats();
                let succeeded = if operation == 2 {
                    map.try_append(&mut other).is_ok()
                } else {
                    match map.try_split_off_in(&n, &right) {
                        Ok(tail) => {
                            Verification::check(&tail);
                            assert!(
                                tail.keys()
                                    .copied()
                                    .eq((0..n).map(|i| i * 2).filter(|&k| k >= n))
                            );
                            true
                        }
                        Err(e) => {
                            let (cause, allocator) = e.into_parts();
                            assert!(matches!(cause, ReserveError::Alloc(_)));
                            assert!(eq(allocator, &right));
                            false
                        }
                    }
                };
                Verification::check(&map);
                Verification::check(&other);
                if succeeded {
                    assert!(attempts > 0);
                    break;
                }
                attempts += 1;
                assert!(old.ptr_eq(BPlus::view(map.test_state()).expect("source remains")));
                assert!(second.ptr_eq(BPlus::view(other.test_state()).expect("second remains")));
                assert!(
                    map.iter()
                        .map(|(&k, &v)| (k, v))
                        .eq((0..n).map(|i| (i * 2, i)))
                );
                assert!(
                    other
                        .iter()
                        .map(|(&k, &v)| (k, v))
                        .eq((0..n).map(|i| (i * 3, -i)))
                );
                assert_eq!(a.inspect_stats().live_blocks(), a_before.live_blocks());
                assert_eq!(b.inspect_stats().live_blocks(), b_before.live_blocks());
                assert_eq!(
                    a.inspect_stats().live_requested_bytes(),
                    a_before.live_requested_bytes()
                );
                assert_eq!(
                    b.inspect_stats().live_requested_bytes(),
                    b_before.live_requested_bytes()
                );
                assert!(request < 96);
            }
            assert_eq!(a.inspect_stats().live_blocks(), Some(0));
            assert_eq!(b.inspect_stats().live_blocks(), Some(0));
        }
    }

    #[test]
    fn rebuilt_trees_keep_contiguous_ranges_and_own_only_their_edges() {
        let n = if cfg!(miri) { 67 } else { 257 };
        let a = allocator();
        let b = allocator();
        let mut map = BTreeMap::new_in(&a);
        for i in 0..n {
            let k = (i * 31 % n) * 2;
            map.try_insert(k, k).expect("shuffled insert");
        }
        for pivot in [-1, 1, n, 2 * n - 2, 2 * n] {
            let Ok(mut tail) = map.try_split_off_in(&pivot, &b) else {
                panic!("split")
            };
            Verification::check(&map);
            Verification::check(&tail);
            assert!(
                map.keys()
                    .copied()
                    .eq((0..n).map(|i| i * 2).filter(|&k| k < pivot))
            );
            assert!(
                tail.keys()
                    .copied()
                    .eq((0..n).map(|i| i * 2).filter(|&k| k >= pivot))
            );
            for (k, v) in tail.try_range_mut(..).expect("valid range") {
                *v = *k + 1;
            }
            map.try_append(&mut tail).expect("append");
            Verification::check(&map);
            Verification::check(&tail);
            assert_eq!(map.len(), n as usize);
            assert_eq!(b.inspect_stats().live_blocks(), Some(0));
            for i in 0..n {
                assert!(map.contains_key(&(2 * i)));
            }
        }
    }
}
