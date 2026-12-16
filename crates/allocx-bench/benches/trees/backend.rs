//! Monomorphized adapters; no trait objects or per-query backend switch.

use std::{
    collections::{BTreeMap as StdMap, BTreeSet as StdSet},
    ops::RangeInclusive,
};

use super::trace::Word;
use crate::{InsertOutcome, Map, Set, SetInsertOutcome};

#[cfg(feature = "diagnostics")]
use super::meter::Meter as Allocator;
#[cfg(feature = "diagnostics")]
use crate::Shape;
#[cfg(not(feature = "diagnostics"))]
use allocx_bench::HostSystem as Allocator;

pub(super) type TestMap<K, V> = Map<K, V, Allocator>;
pub(super) type TestSet<K> = Set<K, Allocator>;

pub(super) trait Tree<K: Word, V: Word>: Sized {
    fn empty() -> Self;

    fn len(&self) -> usize;

    fn insert_one(&mut self, k: K, v: V) -> Result<Option<V>, (K, V)>;

    fn contains(&self, k: &K) -> bool;

    fn get(&self, k: &K) -> Option<&V>;

    fn remove(&mut self, k: &K) -> Option<V>;

    fn pop(&mut self, last: bool) -> Option<(K, V)>;

    fn ordered(&self) -> impl DoubleEndedIterator<Item = (K, V)>;

    fn between(&self, bounds: RangeInclusive<K>) -> impl DoubleEndedIterator<Item = (K, V)>;

    fn mutate(&mut self, _key: &K) -> Option<&mut V> {
        None
    }

    fn duplicate(&self) -> Self;

    fn clear(&mut self);

    #[cfg(feature = "diagnostics")]
    fn shape(&self) -> Option<Shape> {
        None
    }
}

impl<K: Word, V: Word> Tree<K, V> for TestMap<K, V> {
    fn empty() -> Self {
        Self::new_in(Allocator)
    }

    fn len(&self) -> usize {
        self.len()
    }

    fn insert_one(&mut self, k: K, v: V) -> Result<Option<V>, (K, V)> {
        match self.try_insert(k, v) {
            Ok(InsertOutcome::Inserted) => Ok(None),
            Ok(InsertOutcome::Replaced { old_value, .. }) => Ok(Some(old_value)),
            Err(error) => Err(error.into_inputs()),
        }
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
        self.try_range(bounds)
            .expect("ordered bounds")
            .map(|(&k, &v)| (k, v))
    }

    fn duplicate(&self) -> Self {
        self.try_clone().expect("tree clone")
    }

    fn clear(&mut self) {
        self.clear();
    }

    #[cfg(feature = "diagnostics")]
    fn shape(&self) -> Option<Shape> {
        Some(self.diagnostic_structure())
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

impl<K: Word> Tree<K, ()> for TestSet<K> {
    fn empty() -> Self {
        Self::new_in(Allocator)
    }

    fn len(&self) -> usize {
        self.len()
    }

    fn insert_one(&mut self, k: K, _: ()) -> Result<Option<()>, (K, ())> {
        match self.try_insert(k) {
            Ok(SetInsertOutcome::Inserted) => Ok(None),
            Ok(SetInsertOutcome::AlreadyPresent(_)) => Ok(Some(())),
            Err(error) => Err((error.into_value(), ())),
        }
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
        self.try_range(bounds)
            .expect("ordered bounds")
            .map(|&k| (k, ()))
    }

    fn duplicate(&self) -> Self {
        self.try_clone().expect("tree clone")
    }

    fn clear(&mut self) {
        self.clear();
    }

    #[cfg(feature = "diagnostics")]
    fn shape(&self) -> Option<Shape> {
        Some(self.diagnostic_structure())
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
