//! Monomorphized adapters; no trait objects or per-query backend switch.

use std::{
    collections::{BTreeMap as StdMap, BTreeSet as StdSet},
    ops::RangeInclusive,
};

use super::trace::Word;

/// Common structural counters; internal keys need not carry payloads.
pub struct Shape {
    /// All live nodes.
    pub node_count: usize,
    /// Live leaves.
    pub leaf_count: usize,
    /// Live internal nodes.
    pub internal_count: usize,
    /// Pairs, counted once per key.
    pub entries: usize,
    /// Root-to-leaf edge count.
    pub height: usize,
    /// Smallest leaf occupancy.
    pub min_leaf_entries: usize,
    /// Greatest leaf occupancy.
    pub max_leaf_entries: usize,
    /// Total leaf slots.
    pub leaf_capacity: usize,
    /// Live child edges.
    pub internal_child_count: usize,
    /// Total child slots.
    pub internal_child_capacity: usize,
}

/// Static operation adapter used by both the reference and candidate.
pub trait Tree<K: Word, V: Word>: Sized {
    /// Create an empty tree in the selected domain.
    fn empty() -> Self;

    /// Number of distinct keys.
    fn len(&self) -> usize;

    /// Whether there are no keys.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Return the replaced value or, on refusal, both inputs.
    fn insert_one(&mut self, k: K, v: V) -> Result<Option<V>, (K, V)>;

    /// Check membership without fetching a value.
    fn contains(&self, k: &K) -> bool;

    /// Look up a value.
    fn get(&self, k: &K) -> Option<&V>;

    /// Remove and return one payload.
    fn remove(&mut self, k: &K) -> Option<V>;

    /// Remove the greatest key if last, otherwise the least key.
    fn pop(&mut self, last: bool) -> Option<(K, V)>;

    /// Iterate pairs in ascending order.
    fn ordered(&self) -> impl DoubleEndedIterator<Item = (K, V)>;

    /// Iterate pairs in an inclusive key range.
    fn between(&self, bounds: RangeInclusive<K>) -> impl DoubleEndedIterator<Item = (K, V)>;

    /// Borrow a stored payload for mutation (map workloads only).
    fn mutate(&mut self, _key: &K) -> Option<&mut V> {
        None
    }

    /// Clone the tree.
    fn duplicate(&self) -> Self;

    /// Remove every pair.
    fn clear(&mut self);

    /// Capture normalized structure for the audit variant.
    fn shape(&self) -> Option<Shape> {
        None
    }
}

impl<K: Word, V: Word> Tree<K, V> for StdMap<K, V> {
    fn empty() -> Self {
        Self::new()
    }

    fn len(&self) -> usize {
        self.len()
    }

    fn insert_one(&mut self, k: K, v: V) -> Result<Option<V>, (K, V)> {
        Ok(self.insert(k, v))
    }

    fn contains(&self, k: &K) -> bool {
        self.contains_key(k)
    }

    fn get(&self, k: &K) -> Option<&V> {
        self.get(k)
    }

    fn mutate(&mut self, k: &K) -> Option<&mut V> {
        self.get_mut(k)
    }

    fn remove(&mut self, k: &K) -> Option<V> {
        self.remove(k)
    }

    fn pop(&mut self, last: bool) -> Option<(K, V)> {
        if last {
            self.pop_last()
        } else {
            self.pop_first()
        }
    }

    fn ordered(&self) -> impl DoubleEndedIterator<Item = (K, V)> {
        self.iter().map(|(&k, &v)| (k, v))
    }

    fn between(&self, bounds: RangeInclusive<K>) -> impl DoubleEndedIterator<Item = (K, V)> {
        self.range(bounds).map(|(&k, &v)| (k, v))
    }

    fn duplicate(&self) -> Self {
        self.clone()
    }

    fn clear(&mut self) {
        self.clear();
    }
}

impl<K: Word> Tree<K, ()> for StdSet<K> {
    fn empty() -> Self {
        Self::new()
    }

    fn len(&self) -> usize {
        self.len()
    }

    fn insert_one(&mut self, k: K, _: ()) -> Result<Option<()>, (K, ())> {
        Ok((!self.insert(k)).then_some(()))
    }

    fn contains(&self, k: &K) -> bool {
        self.contains(k)
    }

    fn get(&self, k: &K) -> Option<&()> {
        self.get(k).map(|_| &())
    }

    fn remove(&mut self, k: &K) -> Option<()> {
        self.remove(k).then_some(())
    }

    fn pop(&mut self, last: bool) -> Option<(K, ())> {
        if last {
            self.pop_last()
        } else {
            self.pop_first()
        }
        .map(|k| (k, ()))
    }

    fn ordered(&self) -> impl DoubleEndedIterator<Item = (K, ())> {
        self.iter().map(|&k| (k, ()))
    }

    fn between(&self, bounds: RangeInclusive<K>) -> impl DoubleEndedIterator<Item = (K, ())> {
        self.range(bounds).map(|&k| (k, ()))
    }

    fn duplicate(&self) -> Self {
        self.clone()
    }

    fn clear(&mut self) {
        self.clear();
    }
}
