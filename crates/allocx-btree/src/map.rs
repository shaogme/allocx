use core::{borrow::Borrow, ops::RangeBounds};

use allocx_core::{Release, ReserveError};

use crate::{
    iter::{Iter, IterMut, Range},
    node::NodePtr,
    ops::{TreeEditor, TreeStorage},
    search::TreeSearch,
};

#[cfg(feature = "diagnostics")]
use core::sync::atomic::{AtomicUsize, Ordering};

#[cfg(feature = "diagnostics")]
static SPLITS: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static BORROWS: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static MERGES: AtomicUsize = AtomicUsize::new(0);

/// A snapshot of structural changes made by allocator-aware B-tree mutations.
#[cfg(feature = "diagnostics")]
pub struct BTreeMutationCounts {
    /// Number of node split operations.
    pub splits: usize,
    /// Number of sibling rotations that repaired underflow.
    pub borrows: usize,
    /// Number of sibling merge operations that repaired underflow.
    pub merges: usize,
}

/// Resets and reads process-wide B-tree mutation counters for diagnostic runs.
#[cfg(feature = "diagnostics")]
pub struct BTreeDiagnostics;

#[cfg(feature = "diagnostics")]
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

#[derive(Debug)]
/// The result of inserting a key/value pair into a B-tree map.
pub enum InsertOutcome<K, V> {
    /// The key was absent and the pair was inserted.
    Inserted,
    /// The key was already present; the stored key remains and its value was replaced.
    Replaced {
        /// The new key that was not stored because an equal key already existed.
        unused_key: K,
        /// The value that was previously stored for the key.
        old_value: V,
    },
}

/// A failed map insertion that retains both input values.
#[derive(Debug)]
pub struct TreeInsertError<K, V> {
    error: ReserveError,
    key: K,
    value: V,
}

impl<K, V> TreeInsertError<K, V> {
    /// Returns the capacity or allocation error that prevented insertion.
    pub const fn error(&self) -> ReserveError {
        self.error
    }

    /// Recovers the key and value that were not inserted.
    pub fn into_inputs(self) -> (K, V) {
        (self.key, self.value)
    }

    pub(crate) fn new(error: ReserveError, key: K, value: V) -> Self {
        Self { error, key, value }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
/// Why a B-tree range could not be constructed.
pub enum RangeError {
    /// The start bound is greater than the end bound, or equal bounds are both excluded.
    InvalidBounds,
}

/// An ordered map backed by nodes in an explicitly supplied allocator domain.
pub struct BTreeMap<K, V, A: Release> {
    root: Option<NodePtr<K, V>>,
    len: usize,
    height: usize,
    allocator: A,
}

impl<K, V, A: Release> BTreeMap<K, V, A> {
    /// Creates an empty map without requesting node storage.
    pub fn new_in(allocator: A) -> Self {
        Self {
            root: None,
            len: 0,
            height: 0,
            allocator,
        }
    }

    /// Returns the number of key/value pairs.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns whether the map contains no pairs.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the allocator handle used for future node allocations and releases.
    pub const fn allocator(&self) -> &A {
        &self.allocator
    }

    /// Returns the value associated with `key`, if present.
    ///
    /// The query may be borrowed from a type compatible with the stored key.
    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        let (node, index) = TreeSearch::find(self.root, key)?;
        // SAFETY: `find` returns a live initialized value slot in this shared map.
        Some(unsafe { &*node.value(index) })
    }

    /// Returns the stored key and value associated with `key`, if present.
    pub fn get_key_value<Q: Ord + ?Sized>(&self, key: &Q) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
    {
        let (node, index) = TreeSearch::find(self.root, key)?;
        // SAFETY: `find` returns live initialized key and value slots in this map.
        Some(unsafe { (&*node.key(index), &*node.value(index)) })
    }

    /// Returns mutable access to the value associated with `key`, if present.
    pub fn get_mut<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        let (node, index) = TreeSearch::find(self.root, key)?;
        // SAFETY: `&mut self` excludes other access and this is one initialized value slot.
        Some(unsafe { &mut *node.value_pointer(index) })
    }

    /// Inserts a pair, replacing the value for an equal key when one exists.
    ///
    /// On allocation failure the error retains the input key and value, and the map is unchanged.
    pub fn try_insert(
        &mut self,
        key: K,
        value: V,
    ) -> Result<InsertOutcome<K, V>, TreeInsertError<K, V>>
    where
        K: Ord,
    {
        TreeEditor::new(
            &self.allocator,
            &mut self.root,
            &mut self.len,
            &mut self.height,
        )
        .try_insert(key, value)
    }

    /// Removes and returns the stored key and value for `key`, if present.
    pub fn remove_entry<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
    {
        TreeEditor::new(
            &self.allocator,
            &mut self.root,
            &mut self.len,
            &mut self.height,
        )
        .remove_entry(key)
    }

    /// Removes the pair for `key` and returns its value, if present.
    pub fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        let (removed_key, value) = self.remove_entry(key)?;
        drop(removed_key);
        Some(value)
    }

    /// Returns the pair with the smallest key, if the map is not empty.
    pub fn first_key_value(&self) -> Option<(&K, &V)> {
        let mut node = self.root?;
        while !node.is_leaf() {
            node = node.child(0)?;
        }
        if node.len() == 0 {
            return None;
        }
        // SAFETY: A non-empty root-to-leaf walk ends at an initialized first entry.
        Some(unsafe { (&*node.key(0), &*node.value(0)) })
    }

    /// Returns the pair with the largest key, if the map is not empty.
    pub fn last_key_value(&self) -> Option<(&K, &V)> {
        let mut node = self.root?;
        while !node.is_leaf() {
            node = node.child(node.len())?;
        }
        let index = node.len().checked_sub(1)?;
        // SAFETY: A non-empty root-to-leaf walk ends at an initialized last entry.
        Some(unsafe { (&*node.key(index), &*node.value(index)) })
    }

    /// Removes and returns the pair with the smallest key.
    pub fn pop_first(&mut self) -> Option<(K, V)> {
        TreeEditor::new(
            &self.allocator,
            &mut self.root,
            &mut self.len,
            &mut self.height,
        )
        .pop_first()
    }

    /// Removes and returns the pair with the largest key.
    pub fn pop_last(&mut self) -> Option<(K, V)> {
        TreeEditor::new(
            &self.allocator,
            &mut self.root,
            &mut self.len,
            &mut self.height,
        )
        .pop_last()
    }

    /// Returns a double-ended iterator over pairs in key order.
    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter::new(self.root, self.len)
    }

    /// Returns a double-ended iterator with mutable access to values in key order.
    pub fn iter_mut(&mut self) -> IterMut<'_, K, V> {
        IterMut::new(self.root, self.len)
    }

    /// Returns an iterator over pairs within `bounds`, in key order.
    ///
    /// Returns [`RangeError::InvalidBounds`] when the bounds are reversed or exclude the same key.
    pub fn try_range<Q, R>(&self, bounds: R) -> Result<Range<'_, K, V>, RangeError>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
        R: RangeBounds<Q>,
    {
        Range::new(self.root, self.len, bounds)
    }

    /// Clones the map into a new, explicitly supplied allocator domain.
    ///
    /// The source is unchanged if allocation fails or a value clone unwinds.
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<BTreeMap<K, V, B>, ReserveError>
    where
        K: Clone,
        V: Clone,
    {
        let root = match self.root {
            Some(root) => Some(TreeStorage::clone_subtree(&allocator, root)?),
            None => None,
        };
        Ok(BTreeMap {
            root,
            len: self.len,
            height: self.height,
            allocator,
        })
    }

    /// Clones this map into a cloned allocator handle's domain.
    pub fn try_clone(&self) -> Result<Self, ReserveError>
    where
        K: Clone,
        V: Clone,
        A: Clone,
    {
        self.try_clone_in(self.allocator.clone())
    }

    /// Removes all pairs while retaining the allocator handle.
    pub fn clear(&mut self) {
        TreeEditor::new(
            &self.allocator,
            &mut self.root,
            &mut self.len,
            &mut self.height,
        )
        .clear();
    }
}

impl<K, V, A: Release> Drop for BTreeMap<K, V, A> {
    fn drop(&mut self) {
        self.clear();
    }
}

// SAFETY: The map uniquely owns every node and payload; moving the allocator handle preserves its
// allocation domain, and `Send` on all owned types permits exclusive access on the new thread.
unsafe impl<K: Send, V: Send, A: Release + Send> Send for BTreeMap<K, V, A> {}

// SAFETY: Shared map access only reads initialized keys and values; requiring `Sync` for payloads
// and allocator makes those reads valid across threads.
unsafe impl<K: Sync, V: Sync, A: Release + Sync> Sync for BTreeMap<K, V, A> {}

#[cfg(test)]
mod tests {
    use core::{
        cell::Cell,
        cmp::Ordering,
        mem::size_of,
        num::NonZeroUsize,
        ops::Bound,
        ptr::eq,
        sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
    };
    use std::{
        collections::BTreeMap as OracleMap,
        panic::{AssertUnwindSafe, catch_unwind},
        vec::Vec,
    };

    use allocx_core::{Inspect, InspectCounter, InspectNode, InspectOutput, MemoryStats, Release};
    use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

    use crate::{
        BTreeMap, InsertOutcome,
        node::{MAX_KEYS, MIN_KEYS, NodePtr},
        search::{SearchResult, TreeSearch},
    };

    use super::RangeError;

    #[cfg(feature = "diagnostics")]
    use crate::BTreeDiagnostics;

    fn inner_stats<A: Inspect>(allocator: &A) -> MemoryStats {
        let mut nodes: [Option<InspectNode>; 2] = [None; 2];
        let mut counters: [Option<InspectCounter>; 0] = [];
        let Ok(mut output) = InspectOutput::new(&mut nodes, &mut counters) else {
            return MemoryStats::default();
        };
        output.capture(allocator);
        output
            .nodes()
            .get(1)
            .and_then(Option::as_ref)
            .map_or_else(MemoryStats::default, |node| node.stats())
    }

    struct KeyBounds<'a, K> {
        lower: Option<&'a K>,
        upper: Option<&'a K>,
    }

    struct TreeFacts {
        leaf_depth: Option<usize>,
    }

    struct PanicKey<'a> {
        value: i32,
        panic: &'a Cell<bool>,
    }

    struct DropKey<'a> {
        value: i32,
        drops: &'a Cell<usize>,
    }

    struct DropValue<'a>(&'a Cell<usize>);

    struct ClonePanicKey<'a> {
        value: i32,
        clones: &'a Cell<usize>,
        panic_at: usize,
        drops: &'a Cell<usize>,
    }

    struct PanicDropValue<'a> {
        panic: &'a Cell<bool>,
        drops: &'a Cell<usize>,
    }

    struct CountedKey<'a> {
        value: i32,
        comparisons: &'a Cell<usize>,
    }

    #[derive(Clone)]
    struct CloneOnly;

    struct ZeroValue;

    static ZERO_VALUE_DROPS: AtomicUsize = AtomicUsize::new(0);

    impl PartialEq for PanicKey<'_> {
        fn eq(&self, other: &Self) -> bool {
            self.value == other.value
        }
    }

    impl Eq for PanicKey<'_> {}

    impl PartialOrd for PanicKey<'_> {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    impl Ord for PanicKey<'_> {
        fn cmp(&self, other: &Self) -> Ordering {
            if self.panic.get() || other.panic.get() {
                panic!("injected comparison panic");
            }
            self.value.cmp(&other.value)
        }
    }

    impl PartialEq for DropKey<'_> {
        fn eq(&self, other: &Self) -> bool {
            self.value == other.value
        }
    }

    impl Eq for DropKey<'_> {}

    impl PartialOrd for DropKey<'_> {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    impl Ord for DropKey<'_> {
        fn cmp(&self, other: &Self) -> Ordering {
            self.value.cmp(&other.value)
        }
    }

    impl Drop for DropKey<'_> {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
        }
    }

    impl Drop for DropValue<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    impl Clone for ClonePanicKey<'_> {
        fn clone(&self) -> Self {
            let clones = self.clones.get() + 1;
            self.clones.set(clones);
            assert_ne!(clones, self.panic_at, "injected clone panic");
            Self {
                value: self.value,
                clones: self.clones,
                panic_at: self.panic_at,
                drops: self.drops,
            }
        }
    }

    impl PartialEq for ClonePanicKey<'_> {
        fn eq(&self, other: &Self) -> bool {
            self.value == other.value
        }
    }

    impl Eq for ClonePanicKey<'_> {}

    impl PartialOrd for ClonePanicKey<'_> {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    impl Ord for ClonePanicKey<'_> {
        fn cmp(&self, other: &Self) -> Ordering {
            self.value.cmp(&other.value)
        }
    }

    impl Drop for ClonePanicKey<'_> {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
        }
    }

    impl Drop for PanicDropValue<'_> {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
            assert!(!self.panic.replace(false), "injected value drop panic");
        }
    }

    impl PartialEq for CountedKey<'_> {
        fn eq(&self, other: &Self) -> bool {
            self.value == other.value
        }
    }

    impl Eq for CountedKey<'_> {}

    impl PartialOrd for CountedKey<'_> {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    impl Ord for CountedKey<'_> {
        fn cmp(&self, other: &Self) -> Ordering {
            self.comparisons.set(self.comparisons.get() + 1);
            self.value.cmp(&other.value)
        }
    }

    impl Drop for ZeroValue {
        fn drop(&mut self) {
            ZERO_VALUE_DROPS.fetch_add(1, AtomicOrdering::Relaxed);
        }
    }

    fn allocator() -> ModelAllocator {
        match ModelAllocator::new(ModelConfig {
            region_bytes: 2_000_000,
            max_alignment: 128,
            max_metadata_records: 512,
        }) {
            Ok(allocator) => allocator,
            Err(error) => panic!("model allocator setup failed: {error}"),
        }
    }

    fn validate_node<K: Ord, V>(
        node: NodePtr<K, V>,
        is_root: bool,
        depth: usize,
        bounds: KeyBounds<'_, K>,
        facts: &mut TreeFacts,
    ) -> usize {
        let len = node.len();
        assert!(len <= MAX_KEYS);
        assert!(is_root || len >= MIN_KEYS);
        assert!(!is_root || len > 0);
        if !node.is_leaf() {
            assert!(!is_root || len >= 1);
        }
        let mut entries = len;
        let mut child_index = 0;
        if node.is_leaf() {
            match facts.leaf_depth {
                Some(leaf_depth) => assert_eq!(leaf_depth, depth),
                None => facts.leaf_depth = Some(depth),
            }
        } else {
            while child_index <= len {
                let lower = if child_index == 0 {
                    bounds.lower
                } else {
                    // SAFETY: `child_index - 1` is in the initialized key prefix.
                    Some(unsafe { &*node.key(child_index - 1) })
                };
                let upper = if child_index == len {
                    bounds.upper
                } else {
                    // SAFETY: `child_index` is in the initialized key prefix.
                    Some(unsafe { &*node.key(child_index) })
                };
                let child = match node.child(child_index) {
                    Some(child) => child,
                    None => panic!("internal child slot is missing"),
                };
                entries +=
                    validate_node(child, false, depth + 1, KeyBounds { lower, upper }, facts);
                child_index += 1;
            }
        }
        let mut index = 0;
        while index < len {
            // SAFETY: Keys in the active prefix are initialized by the representation invariant.
            let key = unsafe { &*node.key(index) };
            if let Some(lower) = bounds.lower {
                assert!(lower < key);
            }
            if let Some(upper) = bounds.upper {
                assert!(key < upper);
            }
            if index > 0 {
                // SAFETY: Both keys are in the initialized prefix.
                assert!(unsafe { &*node.key(index - 1) } < key);
            }
            index += 1;
        }
        entries
    }

    fn validate<K: Ord, V, A: Release>(map: &BTreeMap<K, V, A>) {
        assert_eq!(map.root.is_none(), map.len == 0);
        if let Some(root) = map.root {
            let mut facts = TreeFacts { leaf_depth: None };
            let entries = validate_node(
                root,
                true,
                0,
                KeyBounds {
                    lower: None,
                    upper: None,
                },
                &mut facts,
            );
            assert_eq!(entries, map.len);
            assert_eq!(facts.leaf_depth, Some(map.height));
        }
    }

    fn assert_same_shape<K, V>(left: NodePtr<K, V>, right: NodePtr<K, V>) {
        assert_eq!(left.is_leaf(), right.is_leaf());
        assert_eq!(left.len(), right.len());
        if !left.is_leaf() {
            let mut index = 0;
            while index <= left.len() {
                let Some(left_child) = left.child(index) else {
                    panic!("source internal node is missing a child");
                };
                let Some(right_child) = right.child(index) else {
                    panic!("cloned internal node is missing a child");
                };
                assert_same_shape(left_child, right_child);
                index += 1;
            }
        }
    }

    fn compare_contents<A: Release>(map: &BTreeMap<i32, i32, A>, oracle: &OracleMap<i32, i32>) {
        let actual: Vec<(i32, i32)> = map.iter().map(|(key, value)| (*key, *value)).collect();
        let expected: Vec<(i32, i32)> = oracle.iter().map(|(key, value)| (*key, *value)).collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn randomized_insert_remove_and_iteration_preserve_btree_invariants() {
        let mut map = BTreeMap::new_in(allocator());
        let mut oracle = OracleMap::new();
        let mut state = 0x4D59_5DF4_D0F3_3173_u64;
        let mut step: i32 = 0;
        #[cfg(miri)]
        let operation_count = 64;
        #[cfg(not(miri))]
        let operation_count = 6000;
        while step < operation_count {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let key = ((state >> 21) % 2048) as i32;
            if state & 3 != 0 {
                let value = key.wrapping_mul(17).wrapping_add(step);
                let outcome = map.try_insert(key, value);
                let previous = oracle.insert(key, value);
                match outcome {
                    Ok(InsertOutcome::Inserted) => assert_eq!(previous, None),
                    Ok(InsertOutcome::Replaced {
                        unused_key,
                        old_value,
                    }) => {
                        assert_eq!(unused_key, key);
                        assert_eq!(previous, Some(old_value));
                    }
                    Err(_) => panic!("insertion unexpectedly failed"),
                }
            } else {
                assert_eq!(map.remove_entry(&key), oracle.remove_entry(&key));
            }
            if step % 19 == 0 {
                validate(&map);
                compare_contents(&map, &oracle);
            }
            step += 1;
        }
        validate(&map);
        compare_contents(&map, &oracle);
        while !oracle.is_empty() {
            let removed = if oracle.len() % 2 == 0 {
                map.pop_first()
            } else {
                map.pop_last()
            };
            let expected = if oracle.len() % 2 == 0 {
                oracle.pop_first()
            } else {
                oracle.pop_last()
            };
            assert_eq!(removed, expected);
            validate(&map);
        }
        assert!(map.is_empty());
    }

    #[test]
    fn failed_root_growth_releases_reserved_nodes_and_preserves_inputs() {
        let mut oracle = OracleMap::new();
        for key in 0..MAX_KEYS as i32 {
            oracle.insert(key, key * 3);
        }
        for failed_request in [2, 3] {
            let fail_on_request = match NonZeroUsize::new(failed_request) {
                Some(request) => request,
                None => panic!("the injected request number must be non-zero"),
            };
            let allocator = FaultInjectingAllocator::new(allocator(), Some(fail_on_request));
            let mut map = BTreeMap::new_in(allocator);
            for key in 0..MAX_KEYS as i32 {
                assert!(map.try_insert(key, key * 3).is_ok());
            }
            let Some(root_before) = map.root else {
                panic!("the full tree must have a root");
            };
            let live_blocks_before = inner_stats(map.allocator()).live_blocks();

            let full_key = MAX_KEYS as i32;
            let error = match map.try_insert(full_key, full_key * 3) {
                Ok(_) => panic!("the selected node reservation must fail"),
                Err(error) => error,
            };
            assert_eq!(error.into_inputs(), (full_key, full_key * 3));
            let Some(root_after) = map.root else {
                panic!("a failed insertion must preserve the root");
            };
            assert_same_shape(root_before, root_after);
            validate(&map);
            compare_contents(&map, &oracle);
            assert_eq!(map.len(), MAX_KEYS);
            assert_eq!(
                inner_stats(map.allocator()).live_blocks(),
                live_blocks_before
            );
            assert_eq!(map.allocator().requests_seen(), failed_request);
        }
    }

    #[test]
    fn root_split_handles_every_leaf_insertion_position() {
        for missing in 0..MAX_KEYS as i32 + 1 {
            let mut map = BTreeMap::new_in(allocator());
            let mut oracle = OracleMap::new();
            for key in 0..MAX_KEYS as i32 + 1 {
                if key != missing {
                    assert!(map.try_insert(key, key * 3).is_ok());
                    oracle.insert(key, key * 3);
                }
            }
            assert!(matches!(
                map.try_insert(missing, missing * 3),
                Ok(InsertOutcome::Inserted)
            ));
            oracle.insert(missing, missing * 3);
            validate(&map);
            compare_contents(&map, &oracle);
        }
    }

    #[test]
    fn non_splitting_insert_does_not_request_an_allocation() {
        let allocator = FaultInjectingAllocator::new(allocator(), None);
        let mut map = BTreeMap::new_in(allocator);
        for key in 0..MIN_KEYS as i32 {
            assert!(map.try_insert(key, key).is_ok());
        }
        let requests_before = map.allocator().requests_seen();
        assert!(matches!(
            map.try_insert(MIN_KEYS as i32, MIN_KEYS as i32),
            Ok(InsertOutcome::Inserted)
        ));
        assert_eq!(map.allocator().requests_seen(), requests_before);
        validate(&map);
    }

    #[test]
    fn node_pointer_uses_one_machine_word() {
        assert_eq!(size_of::<NodePtr<u8, u8>>(), size_of::<usize>());
    }

    #[test]
    fn binary_search_and_range_iteration_bound_key_comparisons() {
        let comparisons = Cell::new(0);
        let mut small_map = BTreeMap::new_in(allocator());
        for value in 0..MAX_KEYS as i32 {
            assert!(
                small_map
                    .try_insert(
                        CountedKey {
                            value: value * 2,
                            comparisons: &comparisons,
                        },
                        value,
                    )
                    .is_ok()
            );
        }
        for value in 0..=MAX_KEYS as i32 * 2 - 1 {
            comparisons.set(0);
            let query = CountedKey {
                value,
                comparisons: &comparisons,
            };
            assert_eq!(
                small_map.get(&query).copied(),
                (value % 2 == 0).then_some(value / 2)
            );
            let comparison_bound = usize::BITS as usize - MAX_KEYS.leading_zeros() as usize;
            assert!(comparisons.get() <= comparison_bound);
        }

        let mut map = BTreeMap::new_in(allocator());
        for value in 0..128 {
            assert!(
                map.try_insert(
                    CountedKey {
                        value,
                        comparisons: &comparisons,
                    },
                    value,
                )
                .is_ok()
            );
        }
        let lower = CountedKey {
            value: 17,
            comparisons: &comparisons,
        };
        let upper = CountedKey {
            value: 109,
            comparisons: &comparisons,
        };
        let mut range = match map.try_range((Bound::Included(&lower), Bound::Excluded(&upper))) {
            Ok(range) => range,
            Err(_) => panic!("valid counted-key range was rejected"),
        };
        comparisons.set(0);
        let mut count = 0;
        while count < 20 {
            assert!(range.next().is_some());
            assert!(range.next_back().is_some());
            count += 1;
        }
        assert_eq!(comparisons.get(), 0);
    }

    #[test]
    fn split_planning_can_read_the_path_backwards_without_consuming_it() {
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..256 {
            assert!(map.try_insert(key, key).is_ok());
        }

        let SearchResult::Vacant {
            path: reverse_path, ..
        } = TreeSearch::search(map.root, &256)
        else {
            panic!("the absent key must produce an insertion path");
        };
        let SearchResult::Vacant {
            path: mut consumed_path,
            ..
        } = TreeSearch::search(map.root, &256)
        else {
            panic!("the absent key must produce an insertion path");
        };

        let mut offset = 0;
        loop {
            match (reverse_path.frame_from_end(offset), consumed_path.pop()) {
                (Some(reverse_frame), Some(consumed_frame)) => {
                    assert!(reverse_frame.node().ptr_eq(consumed_frame.node()));
                    assert_eq!(reverse_frame.child_index(), consumed_frame.child_index());
                }
                (None, None) => break,
                _ => panic!("reverse indexing and path consumption must agree"),
            }
            offset += 1;
        }
        assert!(reverse_path.frame_from_end(usize::MAX).is_none());
    }

    #[test]
    fn clone_allocation_failure_releases_partial_tree_and_preserves_source() {
        let mut source = BTreeMap::new_in(allocator());
        for key in 0..128 {
            assert!(source.try_insert(key, key * 7).is_ok());
        }
        let failing_allocator = FaultInjectingAllocator::new(allocator(), NonZeroUsize::new(3));
        assert!(source.try_clone_in(&failing_allocator).is_err());
        assert_eq!(failing_allocator.requests_seen(), 3);
        assert_eq!(inner_stats(&failing_allocator).live_blocks(), Some(0));
        assert_eq!(source.len(), 128);
        for key in 0..128 {
            assert_eq!(source.get(&key), Some(&(key * 7)));
        }
        validate(&source);
        let clone = match source.try_clone_in(allocator()) {
            Ok(clone) => clone,
            Err(error) => panic!("clone allocation failed after failure test: {error}"),
        };
        assert_eq!(clone.height, source.height);
        assert!(source.iter().eq(clone.iter()));
        let (Some(source_root), Some(clone_root)) = (source.root, clone.root) else {
            panic!("non-empty tree clone must have a root");
        };
        assert_same_shape(source_root, clone_root);
        validate(&clone);
    }

    #[test]
    fn clone_panic_drops_the_initialized_clone_prefix() {
        let clones = Cell::new(0);
        let clone_drops = Cell::new(0);
        let mut source = BTreeMap::new_in(allocator());
        for value in 0..32 {
            assert!(
                source
                    .try_insert(
                        ClonePanicKey {
                            value,
                            clones: &clones,
                            panic_at: 9,
                            drops: &clone_drops,
                        },
                        value,
                    )
                    .is_ok()
            );
        }
        let result = catch_unwind(AssertUnwindSafe(|| source.try_clone_in(allocator())));
        assert!(result.is_err());
        assert_eq!(clones.get(), 9);
        assert_eq!(clone_drops.get(), 8);
        assert_eq!(source.len(), 32);
        validate(&source);
    }

    #[test]
    fn clear_leaves_internal_tree_empty_when_payload_drop_panics() {
        let panic = Cell::new(true);
        let drops = Cell::new(0);
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..64 {
            assert!(
                map.try_insert(
                    key,
                    PanicDropValue {
                        panic: &panic,
                        drops: &drops,
                    },
                )
                .is_ok()
            );
        }
        let result = catch_unwind(AssertUnwindSafe(|| map.clear()));
        assert!(result.is_err());
        assert!(map.is_empty());
        assert_eq!(drops.get(), 1);
        assert_eq!(map.allocator().inspect_stats().live_blocks(), Some(0));
        let drops_after_clear = drops.get();
        drop(map);
        assert_eq!(drops.get(), drops_after_clear);
    }

    #[test]
    fn ranges_validate_bounds_and_support_interleaved_iteration() {
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..128 {
            assert!(map.try_insert(key, key * 2).is_ok());
        }
        let mut range = match map.try_range((Bound::Excluded(22), Bound::Included(31))) {
            Ok(range) => range,
            Err(_) => panic!("valid range was rejected"),
        };
        assert_eq!(range.next().map(|entry| *entry.0), Some(23));
        assert_eq!(range.next_back().map(|entry| *entry.0), Some(31));
        assert_eq!(range.next_back().map(|entry| *entry.0), Some(30));
        assert_eq!(range.next().map(|entry| *entry.0), Some(24));
        assert_eq!(range.count(), 5);
        assert!(matches!(
            map.try_range((Bound::Excluded(10), Bound::Excluded(10))),
            Err(RangeError::InvalidBounds)
        ));
        let mut singleton = match map.try_range((Bound::Included(31), Bound::Included(31))) {
            Ok(range) => range,
            Err(_) => panic!("single-key range was rejected"),
        };
        assert_eq!(singleton.next().map(|entry| *entry.0), Some(31));
        assert_eq!(singleton.next_back(), None);
        let mut empty = match map.try_range((Bound::Excluded(31), Bound::Included(31))) {
            Ok(range) => range,
            Err(_) => panic!("valid empty range was rejected"),
        };
        assert_eq!(empty.next(), None);
        assert_eq!(empty.next_back(), None);
    }

    #[test]
    fn mutable_double_ended_iteration_yields_each_value_once() {
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..40 {
            assert!(map.try_insert(key, key).is_ok());
        }
        {
            let mut iter = map.iter_mut();
            let Some((first_key, first_value)) = iter.next() else {
                panic!("the first entry must exist");
            };
            let Some((last_key, last_value)) = iter.next_back() else {
                panic!("the last entry must exist");
            };
            assert_eq!((*first_key, *last_key), (0, 39));
            *first_value += 100;
            *last_value += 200;
            assert_eq!(iter.len(), 38);
            for (_, value) in iter {
                *value += 1;
            }
        }
        assert_eq!(map.get(&0), Some(&100));
        assert_eq!(map.get(&39), Some(&239));
        assert_eq!(map.get(&20), Some(&21));
    }

    #[test]
    fn comparison_panic_happens_before_any_tree_mutation() {
        let panic = Cell::new(false);
        let mut map = BTreeMap::new_in(allocator());
        for value in 0..32 {
            assert!(
                map.try_insert(
                    PanicKey {
                        value,
                        panic: &panic
                    },
                    value
                )
                .is_ok()
            );
        }
        let blocks_before = map.allocator().inspect_stats().live_blocks();
        panic.set(true);
        let result = catch_unwind(AssertUnwindSafe(|| {
            map.try_insert(
                PanicKey {
                    value: 35,
                    panic: &panic,
                },
                35,
            )
        }));
        panic.set(false);
        assert!(result.is_err());
        assert_eq!(map.len(), 32);
        assert_eq!(map.allocator().inspect_stats().live_blocks(), blocks_before);
        validate(&map);
        panic.set(true);
        let removal_result = catch_unwind(AssertUnwindSafe(|| {
            map.remove_entry(&PanicKey {
                value: 12,
                panic: &panic,
            })
        }));
        panic.set(false);
        assert!(removal_result.is_err());
        assert_eq!(map.len(), 32);
        assert_eq!(map.allocator().inspect_stats().live_blocks(), blocks_before);
        validate(&map);
        let mut expected = 0;
        for (key, _) in map.iter() {
            assert_eq!(key.value, expected);
            expected += 1;
        }
        assert_eq!(expected, 32);
    }

    #[test]
    fn deletion_rebalances_without_allocating_and_releases_empty_nodes() {
        let fault = FaultInjectingAllocator::new(allocator(), None);
        let mut map = BTreeMap::new_in(fault);
        #[cfg(miri)]
        let entry_count = 64;
        #[cfg(not(miri))]
        let entry_count = 512;
        for key in 0..entry_count {
            assert!(matches!(
                map.try_insert(key, key),
                Ok(InsertOutcome::Inserted)
            ));
        }
        let requests_before = map.allocator().requests_seen();
        for key in 0..entry_count {
            assert_eq!(map.remove_entry(&key), Some((key, key)));
            if key % 31 == 0 {
                validate(&map);
            }
        }
        assert_eq!(map.allocator().requests_seen(), requests_before);
        assert!(map.is_empty());
        assert_eq!(inner_stats(map.allocator()).live_blocks(), Some(0));
    }

    #[test]
    fn clear_and_map_drop_destroy_each_payload_once_and_release_nodes() {
        let key_drops = Cell::new(0);
        let value_drops = Cell::new(0);
        {
            let mut map = BTreeMap::new_in(allocator());
            for value in 0..64 {
                assert!(
                    map.try_insert(
                        DropKey {
                            value,
                            drops: &key_drops,
                        },
                        DropValue(&value_drops),
                    )
                    .is_ok()
                );
            }
            map.clear();
            assert!(map.is_empty());
            assert_eq!(key_drops.get(), 64);
            assert_eq!(value_drops.get(), 64);
            assert_eq!(map.allocator().inspect_stats().live_blocks(), Some(0));
            for value in 0..32 {
                assert!(
                    map.try_insert(
                        DropKey {
                            value,
                            drops: &key_drops,
                        },
                        DropValue(&value_drops),
                    )
                    .is_ok()
                );
            }
        }
        assert_eq!(key_drops.get(), 96);
        assert_eq!(value_drops.get(), 96);
    }

    #[test]
    fn zero_sized_values_keep_logical_slots_during_mutable_iteration_and_drop() {
        ZERO_VALUE_DROPS.store(0, AtomicOrdering::Relaxed);
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..MAX_KEYS as i32 {
            assert!(map.try_insert(key, ZeroValue).is_ok());
        }
        {
            let mut iter = map.iter_mut();
            let Some((_, first_value)) = iter.next() else {
                panic!("the first ZST value must exist");
            };
            let Some((_, last_value)) = iter.next_back() else {
                panic!("the last ZST value must exist");
            };
            assert!(eq(first_value, last_value));
            for _ in iter {}
        }
        drop(map);
        assert_eq!(ZERO_VALUE_DROPS.load(AtomicOrdering::Relaxed), MAX_KEYS);
    }

    #[test]
    fn cloning_an_empty_map_does_not_require_ordering_keys() {
        let map = BTreeMap::<CloneOnly, (), _>::new_in(allocator());
        let clone = match map.try_clone_in(allocator()) {
            Ok(clone) => clone,
            Err(_) => panic!("an empty map clone must not allocate or compare keys"),
        };
        assert!(clone.is_empty());
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn diagnostics_count_split_and_underflow_repair_events() {
        BTreeDiagnostics::reset();
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..256 {
            assert!(map.try_insert(key, key).is_ok());
        }
        assert!(BTreeDiagnostics::snapshot().splits > 0);
        BTreeDiagnostics::reset();
        for key in 0..256 {
            assert!(map.remove(&key).is_some());
        }
        let repairs = BTreeDiagnostics::snapshot();
        assert!(repairs.borrows + repairs.merges > 0);
    }
}
