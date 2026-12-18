//! Static bindings to this crate's ordered collections. The workload, clock,
//! result validation and std reference all live in allocx-bench.

use std::ops::RangeInclusive;

use allocx_bench::{Tree, TreeWord as Word};
use allocx_btree::{BTreeMap as Map, BTreeSet as Set, Backend, InsertOutcome, SetInsertOutcome};

#[cfg(feature = "diagnostics")]
use allocx_bench::{TreeMeter as Allocator, TreeShape as Shape};
#[cfg(feature = "diagnostics")]
use allocx_btree::TreeStructure;

#[cfg(not(feature = "diagnostics"))]
use allocx_bench::HostSystem as Allocator;

pub(super) struct TestMap<K, V, B: Backend>(Map<K, V, Allocator, B>);

pub(super) struct TestSet<K, B: Backend>(Set<K, Allocator, B>);

#[cfg(feature = "diagnostics")]
fn normalize(raw: TreeStructure) -> Shape {
    Shape {
        node_count: raw.node_count,
        leaf_count: raw.leaf_count,
        internal_count: raw.internal_count,
        entries: raw.entries,
        height: raw.height,
        min_leaf_entries: raw.min_leaf_entries,
        max_leaf_entries: raw.max_leaf_entries,
        leaf_capacity: raw.leaf_capacity,
        internal_child_count: raw.internal_child_count,
        internal_child_capacity: raw.internal_child_capacity,
    }
}

impl<K: Word, V: Word, B: Backend> Tree<K, V> for TestMap<K, V, B> {
    fn empty() -> Self {
        Self(Map::with_backend_in(Allocator))
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn insert_one(&mut self, k: K, v: V) -> Result<Option<V>, (K, V)> {
        match self.0.try_insert(k, v) {
            Ok(InsertOutcome::Inserted) => Ok(None),
            Ok(InsertOutcome::Replaced { old_value, .. }) => Ok(Some(old_value)),
            Err(error) => Err(error.into_inputs()),
        }
    }

    fn contains(&self, k: &K) -> bool {
        self.0.contains_key(k)
    }

    fn get(&self, k: &K) -> Option<&V> {
        self.0.get(k)
    }

    fn mutate(&mut self, k: &K) -> Option<&mut V> {
        self.0.get_mut(k)
    }

    fn remove(&mut self, k: &K) -> Option<V> {
        self.0.remove(k)
    }

    fn pop(&mut self, last: bool) -> Option<(K, V)> {
        if last {
            self.0.pop_last()
        } else {
            self.0.pop_first()
        }
    }

    fn ordered(&self) -> impl DoubleEndedIterator<Item = (K, V)> {
        self.0.iter().map(|(&k, &v)| (k, v))
    }

    fn between(&self, bounds: RangeInclusive<K>) -> impl DoubleEndedIterator<Item = (K, V)> {
        self.0
            .try_range(bounds)
            .expect("ordered bounds")
            .map(|(&k, &v)| (k, v))
    }

    fn duplicate(&self) -> Self {
        Self(self.0.try_clone().expect("tree clone"))
    }

    fn clear(&mut self) {
        self.0.clear();
    }

    #[cfg(feature = "diagnostics")]
    fn shape(&self) -> Option<Shape> {
        Some(normalize(self.0.diagnostic_structure()))
    }
}

impl<K: Word, B: Backend> Tree<K, ()> for TestSet<K, B> {
    fn empty() -> Self {
        Self(Set::with_backend_in(Allocator))
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn insert_one(&mut self, k: K, _: ()) -> Result<Option<()>, (K, ())> {
        match self.0.try_insert(k) {
            Ok(SetInsertOutcome::Inserted) => Ok(None),
            Ok(SetInsertOutcome::AlreadyPresent(_)) => Ok(Some(())),
            Err(error) => Err((error.into_value(), ())),
        }
    }

    fn contains(&self, k: &K) -> bool {
        self.0.contains(k)
    }

    fn get(&self, k: &K) -> Option<&()> {
        self.0.get(k).map(|_| &())
    }

    fn remove(&mut self, k: &K) -> Option<()> {
        self.0.remove(k).then_some(())
    }

    fn pop(&mut self, last: bool) -> Option<(K, ())> {
        if last {
            self.0.pop_last()
        } else {
            self.0.pop_first()
        }
        .map(|k| (k, ()))
    }

    fn ordered(&self) -> impl DoubleEndedIterator<Item = (K, ())> {
        self.0.iter().map(|&k| (k, ()))
    }

    fn between(&self, bounds: RangeInclusive<K>) -> impl DoubleEndedIterator<Item = (K, ())> {
        self.0
            .try_range(bounds)
            .expect("ordered bounds")
            .map(|&k| (k, ()))
    }

    fn duplicate(&self) -> Self {
        Self(self.0.try_clone().expect("tree clone"))
    }

    fn clear(&mut self) {
        self.0.clear();
    }

    #[cfg(feature = "diagnostics")]
    fn shape(&self) -> Option<Shape> {
        Some(normalize(self.0.diagnostic_structure()))
    }
}
