use core::{borrow::Borrow, iter::FusedIterator, ops::RangeBounds};

use allocx_core::{Release, ReserveError};

use crate::{
    iter::{Iter, Range},
    map::{BTreeMap, InsertOutcome, RangeError},
};

#[derive(Debug)]
/// The result of inserting a value into a B-tree set.
pub enum SetInsertOutcome<K> {
    /// The value was not already present and was inserted.
    Inserted,
    /// An equal value was already present; this variant returns the unused input.
    AlreadyPresent(K),
}

/// A failed set insertion that retains the input value.
#[derive(Debug)]
pub struct SetInsertError<K> {
    error: ReserveError,
    value: K,
}

impl<K> SetInsertError<K> {
    /// Returns the capacity or allocation error that prevented insertion.
    pub const fn error(&self) -> ReserveError {
        self.error
    }

    /// Recovers the value that was not inserted.
    pub fn into_value(self) -> K {
        self.value
    }

    fn new(error: ReserveError, value: K) -> Self {
        Self { error, value }
    }
}

/// A double-ended iterator over set values in sorted order.
pub struct SetIter<'a, K> {
    inner: Iter<'a, K, ()>,
}

/// A double-ended iterator over set values selected by a range.
pub struct SetRange<'a, K> {
    inner: Range<'a, K, ()>,
}

/// An ordered set backed by nodes in an explicitly supplied allocator domain.
pub struct BTreeSet<K, A: Release> {
    map: BTreeMap<K, (), A>,
}

impl<K, A: Release> BTreeSet<K, A> {
    /// Creates an empty set without requesting node storage.
    pub fn new_in(allocator: A) -> Self {
        Self {
            map: BTreeMap::new_in(allocator),
        }
    }

    /// Returns the number of distinct values.
    pub const fn len(&self) -> usize {
        self.map.len()
    }

    /// Returns whether the set contains no values.
    pub const fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Returns the allocator handle used for future node allocations and releases.
    pub const fn allocator(&self) -> &A {
        self.map.allocator()
    }

    /// Inserts `value`, returning the unused value when an equal one is already present.
    ///
    /// On allocation failure the error retains `value` and the set is unchanged.
    pub fn try_insert(&mut self, value: K) -> Result<SetInsertOutcome<K>, SetInsertError<K>>
    where
        K: Ord,
    {
        match self.map.try_insert(value, ()) {
            Ok(InsertOutcome::Inserted) => Ok(SetInsertOutcome::Inserted),
            Ok(InsertOutcome::Replaced {
                unused_key,
                old_value: (),
            }) => Ok(SetInsertOutcome::AlreadyPresent(unused_key)),
            Err(error) => {
                let reserve_error = error.error();
                let (value, ()) = error.into_inputs();
                Err(SetInsertError::new(reserve_error, value))
            }
        }
    }

    /// Returns the stored value equal to `value`, if present.
    pub fn get<Q: Ord + ?Sized>(&self, value: &Q) -> Option<&K>
    where
        K: Borrow<Q>,
    {
        self.map.get_key_value(value).map(|pair| pair.0)
    }

    /// Reports whether a value equal to `value` is present.
    pub fn contains<Q: Ord + ?Sized>(&self, value: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.get(value).is_some()
    }

    /// Removes and returns the stored value equal to `value`, if present.
    pub fn take<Q: Ord + ?Sized>(&mut self, value: &Q) -> Option<K>
    where
        K: Borrow<Q>,
    {
        self.map.remove_entry(value).map(|pair| pair.0)
    }

    /// Removes the value equal to `value`, returning whether one was present.
    pub fn remove<Q: Ord + ?Sized>(&mut self, value: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.map.remove(value).is_some()
    }

    /// Returns the smallest value, if the set is not empty.
    pub fn first(&self) -> Option<&K> {
        self.map.first_key_value().map(|pair| pair.0)
    }

    /// Returns the largest value, if the set is not empty.
    pub fn last(&self) -> Option<&K> {
        self.map.last_key_value().map(|pair| pair.0)
    }

    /// Removes and returns the smallest value.
    pub fn pop_first(&mut self) -> Option<K> {
        self.map.pop_first().map(|pair| pair.0)
    }

    /// Removes and returns the largest value.
    pub fn pop_last(&mut self) -> Option<K> {
        self.map.pop_last().map(|pair| pair.0)
    }

    /// Returns a double-ended iterator over values in sorted order.
    pub fn iter(&self) -> SetIter<'_, K> {
        SetIter {
            inner: self.map.iter(),
        }
    }

    /// Returns an iterator over values within `bounds`, in sorted order.
    ///
    /// Returns [`RangeError::InvalidBounds`] when the bounds are reversed or exclude the same value.
    pub fn try_range<Q, R>(&self, bounds: R) -> Result<SetRange<'_, K>, RangeError>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
        R: RangeBounds<Q>,
    {
        Ok(SetRange {
            inner: self.map.try_range(bounds)?,
        })
    }

    /// Clones the set into a new, explicitly supplied allocator domain.
    ///
    /// The source is unchanged if allocation fails or a value clone unwinds.
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<BTreeSet<K, B>, ReserveError>
    where
        K: Clone,
    {
        Ok(BTreeSet {
            map: self.map.try_clone_in(allocator)?,
        })
    }

    /// Clones this set into a cloned allocator handle's domain.
    pub fn try_clone(&self) -> Result<Self, ReserveError>
    where
        K: Clone,
        A: Clone,
    {
        self.try_clone_in(self.allocator().clone())
    }

    /// Removes all values while retaining the allocator handle.
    pub fn clear(&mut self) {
        self.map.clear();
    }
}

impl<'a, K> Iterator for SetIter<'a, K> {
    type Item = &'a K;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|pair| pair.0)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<K> DoubleEndedIterator for SetIter<'_, K> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|pair| pair.0)
    }
}

impl<K> ExactSizeIterator for SetIter<'_, K> {}

impl<K> FusedIterator for SetIter<'_, K> {}

impl<'a, K> Iterator for SetRange<'a, K> {
    type Item = &'a K;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|pair| pair.0)
    }
}

impl<K> DoubleEndedIterator for SetRange<'_, K> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|pair| pair.0)
    }
}

impl<K> FusedIterator for SetRange<'_, K> {}

#[cfg(test)]
mod tests {
    use core::{borrow::Borrow, num::NonZeroUsize, ops::Bound};
    use std::vec::Vec;

    use allocx_core::{
        AllocError, Inspect, InspectCounter, InspectNode, InspectOutput, MemoryStats, ReserveError,
    };
    use allocx_testkit::{FaultInjectingAllocator, ModelAllocator, ModelConfig};

    use crate::{BTreeSet, SetInsertOutcome};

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

    #[derive(Clone)]
    struct CloneOnly;

    struct BorrowOnly(i32);

    impl Borrow<i32> for BorrowOnly {
        fn borrow(&self) -> &i32 {
            &self.0
        }
    }

    fn allocator() -> ModelAllocator {
        match ModelAllocator::new(ModelConfig {
            region_bytes: 1_000_000,
            max_alignment: 128,
            max_metadata_records: 512,
        }) {
            Ok(allocator) => allocator,
            Err(error) => panic!("model allocator setup failed: {error}"),
        }
    }

    #[test]
    fn set_reuses_map_storage_and_preserves_duplicate_inputs() {
        let mut set = BTreeSet::new_in(allocator());
        for value in 0..256 {
            assert!(matches!(
                set.try_insert(value),
                Ok(SetInsertOutcome::Inserted)
            ));
        }
        assert!(matches!(
            set.try_insert(128),
            Ok(SetInsertOutcome::AlreadyPresent(128))
        ));
        assert_eq!(set.len(), 256);
        assert_eq!(set.first(), Some(&0));
        assert_eq!(set.last(), Some(&255));
        assert_eq!(set.iter().next_back(), Some(&255));
        let mut range = match set.try_range((Bound::Excluded(120), Bound::Included(126))) {
            Ok(range) => range,
            Err(_) => panic!("valid set range was rejected"),
        };
        assert_eq!(range.next(), Some(&121));
        assert_eq!(range.next_back(), Some(&126));
        assert_eq!(range.count(), 4);
        assert_eq!(set.take(&128), Some(128));
        assert!(!set.contains(&128));
        assert!(set.remove(&127));
        assert!(!set.remove(&127));
        let clone = match set.try_clone_in(allocator()) {
            Ok(clone) => clone,
            Err(_) => panic!("set clone allocation failed"),
        };
        assert_eq!(
            set.iter().copied().collect::<Vec<_>>(),
            clone.iter().copied().collect::<Vec<_>>()
        );
        set.clear();
        assert!(set.is_empty());
    }

    #[test]
    fn set_allocation_failure_returns_the_input_key() {
        let fault = FaultInjectingAllocator::new(allocator(), NonZeroUsize::new(1));
        let mut set = BTreeSet::new_in(fault);
        let error = match set.try_insert(73) {
            Ok(_) => panic!("the injected first allocation must fail"),
            Err(error) => error,
        };
        assert_eq!(error.error(), ReserveError::Alloc(AllocError::exhausted()));
        assert_eq!(error.into_value(), 73);
        assert_eq!(set.allocator().requests_seen(), 1);
        assert_eq!(inner_stats(set.allocator()).live_blocks(), Some(0));
    }

    #[test]
    fn empty_set_clone_does_not_require_ordering_keys() {
        let set = BTreeSet::<CloneOnly, _>::new_in(allocator());
        let clone = match set.try_clone_in(allocator()) {
            Ok(clone) => clone,
            Err(_) => panic!("an empty set clone must not allocate or compare keys"),
        };
        assert!(clone.is_empty());
    }

    #[test]
    fn empty_set_range_only_requires_the_borrowed_query_to_be_ordered() {
        let set = BTreeSet::<BorrowOnly, _>::new_in(allocator());
        let range = match set.try_range(1..4) {
            Ok(range) => range,
            Err(_) => panic!("the range bounds are valid"),
        };
        assert_eq!(range.count(), 0);
    }
}
