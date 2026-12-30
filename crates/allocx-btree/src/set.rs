mod iter;

pub use self::iter::{SetIntoIter, SetIter, SetOperation, SetRange};

#[cfg(feature = "serde")]
use serde::{Serialize, Serializer, ser::SerializeSeq};

use core::{
    borrow::Borrow,
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
    iter::FusedIterator,
    ops::RangeBounds,
};

use allocx_core::{
    AllocatorAware, BuildInError, CollectError, CollectParts, NewIn, PushError, Release,
    ReserveError, TryClone, TryCloneIn, TryExtend, TryFromIterIn,
};

use crate::{
    BPlus,
    backend::Backend,
    iter::FilterCursor,
    map::{BTreeMap, InsertOutcome, RangeError, SortedBuildError},
    set::iter::SetOperationKind,
};

#[cfg(feature = "diagnostics")]
use crate::backend::TreeStructure;

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicCause, PanicReport, Site};
#[cfg(feature = "panic-api")]
use core::iter::{Extend, FromIterator};

/// The result of inserting a value into an ordered set.
#[derive(Debug)]
pub enum SetInsertOutcome<K> {
    /// The value was absent and was inserted.
    Inserted,
    /// An equal value was already present; this variant returns the unused input.
    AlreadyPresent(K),
}

/// A failed ordered set insertion that retains the input value.
#[derive(Debug)]
pub struct SetInsertError<K> {
    error: ReserveError,
    value: K,
}

#[cfg(feature = "panic-api")]
impl<K> DescribePanic for SetInsertError<K> {
    fn panic_cause(&self) -> PanicCause {
        PanicCause::reserve(self.error())
    }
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

/// An ordered set that reuses ordered map nodes for its values.
pub struct BTreeSet<K, A: Release, B: Backend = BPlus> {
    map: BTreeMap<K, (), A, B>,
}

/// Collection failure retaining the committed set, rejected item and input tail.
pub type SetTryFromIterError<I, K, A, B = BPlus> = CollectError<BTreeSet<K, A, B>, K, I>;
/// Named resources recovered from a failed set build.
pub type SetTryFromIterErrorParts<I, K, A, B = BPlus> = CollectParts<BTreeSet<K, A, B>, K, I>;

/// A mutable iterator that removes matching values from its borrowed set.
pub struct SetExtractIf<'a, K: 'a, A: Release + 'a, F, B: Backend = BPlus> {
    filter: B::Filter<'a, K, (), A>,
    predicate: F,
}

impl<K, A: Release, B: Backend> AllocatorAware for BTreeSet<K, A, B> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<K: Clone, A: Release, B: Backend> TryCloneIn for BTreeSet<K, A, B> {
    type Cloned<A2: Release> = BTreeSet<K, A2, B>;

    fn try_clone_in<A2: Release>(&self, allocator: A2) -> Result<Self::Cloned<A2>, ReserveError> {
        self.clone_storage_in(allocator)
    }
}

impl<K: Clone, A: Release + Clone, B: Backend> TryClone for BTreeSet<K, A, B> {
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        <Self as TryCloneIn>::try_clone_in(self, self.allocator().clone())
    }
}

impl<K, A: Release, B: Backend> NewIn for BTreeSet<K, A, B> {
    fn new_in(allocator: A) -> Self {
        Self::with_backend_in(allocator)
    }
}

impl<K: Ord, A: Release, B: Backend> TryExtend<K> for BTreeSet<K, A, B> {
    fn try_extend<I: Iterator<Item = K>>(&mut self, input: &mut I) -> Result<(), PushError<K>> {
        BTreeSet::try_extend(self, input)
    }
}

impl<K: Ord, A: Release, B: Backend> TryFromIterIn for BTreeSet<K, A, B> {
    type Item = K;
    type Error<I: Iterator<Item = Self::Item>> = SetTryFromIterError<I, K, A, B>;

    fn try_from_iter_in<I: IntoIterator<Item = Self::Item>>(
        input: I,
        allocator: A,
    ) -> Result<Self, Self::Error<I::IntoIter>> {
        let mut set = Self::with_backend_in(allocator);
        let mut remaining = input.into_iter();
        if let Err(error) = set.try_extend(&mut remaining) {
            return Err(SetTryFromIterError::new(
                error.error(),
                set,
                error.into_value(),
                remaining,
            ));
        }
        Ok(set)
    }
}

impl<K, A: Release> BTreeSet<K, A> {
    /// Creates an empty set without requesting node storage.
    pub fn new_in(allocator: A) -> Self {
        Self {
            map: BTreeMap::new_in(allocator),
        }
    }

    /// Builds a set from an iterator using a fresh default allocator handle.
    pub fn try_from_iter<I>(items: I) -> Result<Self, SetTryFromIterError<I::IntoIter, K, A>>
    where
        I: IntoIterator<Item = K>,
        K: Ord,
        A: Default,
    {
        <Self as TryFromIterIn>::try_from_iter(items)
    }

    /// Builds a set in `allocator`, retaining the partial result and pending input on failure.
    pub fn try_from_iter_in<I>(
        items: I,
        allocator: A,
    ) -> Result<Self, SetTryFromIterError<I::IntoIter, K, A>>
    where
        I: IntoIterator<Item = K>,
        K: Ord,
    {
        <Self as TryFromIterIn>::try_from_iter_in(items, allocator)
    }

    /// Builds a dense tree in linear time from strictly increasing, occupied slots.
    ///
    /// Validation runs before reservation. Any failure returns the original
    /// allocator and leaves every slot intact. Only success replaces all slots
    /// with None. Unlike streaming collection, duplicates are rejected.
    pub fn try_from_sorted_slots_in(
        input: &mut [Option<K>],
        allocator: A,
    ) -> Result<Self, SortedBuildError<A>>
    where
        K: Ord,
    {
        let map = BTreeMap::from_slots(input, allocator, |key| key, |key| (key, ()))?;
        Ok(Self { map })
    }
}

impl<K, A: Release, B: Backend> BTreeSet<K, A, B> {
    /// Creates an empty set without requesting node storage.
    pub fn with_backend_in(allocator: A) -> Self {
        Self {
            map: BTreeMap::with_backend_in(allocator),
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

    /// Returns live node counts, tree height, and leaf/internal occupancy in a diagnostics build.
    #[cfg(feature = "diagnostics")]
    pub fn diagnostic_structure(&self) -> TreeStructure {
        self.map.diagnostic_structure()
    }

    /// Builds a set in `allocator`, retaining the partial result and pending input on failure.
    pub fn try_from_iter_with_backend_in<I>(
        items: I,
        allocator: A,
    ) -> Result<Self, SetTryFromIterError<I::IntoIter, K, A, B>>
    where
        I: IntoIterator<Item = K>,
        K: Ord,
    {
        <Self as TryFromIterIn>::try_from_iter_in(items, allocator)
    }

    /// Retains the first instance of each key.
    /// On failure, the committed prefix remains and `input` is just past the rejected item.
    pub fn try_extend<I: Iterator<Item = K>>(&mut self, input: &mut I) -> Result<(), PushError<K>>
    where
        K: Ord,
    {
        for key in input {
            self.try_insert(key)
                .map_err(|error| PushError::new(error.error(), error.into_value()))?;
        }
        Ok(())
    }

    /// Inserts value, returning the unused input when it is already present.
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

    /// Inserts a value, returning the unused input on equality.
    ///
    /// # Panics
    /// Panics if insertion cannot reserve storage.
    /// For a recoverable error use [`Self::try_insert`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn insert(&mut self, value: K) -> SetInsertOutcome<K>
    where
        K: Ord,
    {
        PanicReport::or_raise(
            self.try_insert(value),
            const { Site::new("BTreeSet::insert") },
        )
    }

    /// Returns the stored value equal to value, if present.
    pub fn get<Q: Ord + ?Sized>(&self, value: &Q) -> Option<&K>
    where
        K: Borrow<Q>,
    {
        self.map.get_key(value)
    }

    /// Reports whether value is present.
    pub fn contains<Q: Ord + ?Sized>(&self, value: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.get(value).is_some()
    }

    /// Removes and returns the stored value equal to value, if present.
    pub fn take<Q: Ord + ?Sized>(&mut self, value: &Q) -> Option<K>
    where
        K: Borrow<Q>,
    {
        self.map.remove_entry(value).map(|pair| pair.0)
    }

    /// Removes value, returning whether one was present.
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
    pub fn iter(&self) -> SetIter<'_, K, B> {
        SetIter::new(self.map.iter())
    }

    /// Returns an iterator over values within bounds, in sorted order.
    pub fn try_range<Q, R>(&self, bounds: R) -> Result<SetRange<'_, K, B>, RangeError>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
        R: RangeBounds<Q>,
    {
        Ok(SetRange::new(self.map.try_range(bounds)?))
    }

    /// Returns an ordered iterator over the selected values.
    ///
    /// # Panics
    /// Panics if the range bounds are invalid.
    /// For a recoverable error use [`Self::try_range`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn range<Q, R>(&self, bounds: R) -> SetRange<'_, K, B>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
        R: RangeBounds<Q>,
    {
        PanicReport::or_raise(
            self.try_range(bounds),
            const { Site::new("BTreeSet::range") },
        )
    }

    /// Clones the set into a new explicitly supplied allocator domain.
    pub fn try_clone_in<A2: Release>(
        &self,
        allocator: A2,
    ) -> Result<BTreeSet<K, A2, B>, ReserveError>
    where
        K: Clone,
    {
        <Self as TryCloneIn>::try_clone_in(self, allocator)
    }

    fn clone_storage_in<A2: Release>(
        &self,
        allocator: A2,
    ) -> Result<BTreeSet<K, A2, B>, ReserveError>
    where
        K: Clone,
    {
        Ok(BTreeSet {
            map: self.map.try_clone_in(allocator)?,
        })
    }

    /// Clones the set using a cloned allocator handle for its new allocation domain.
    pub fn try_clone(&self) -> Result<Self, ReserveError>
    where
        K: Clone,
        A: Clone,
    {
        <Self as TryClone>::try_clone(self)
    }

    /// Builds a dense tree in linear time from strictly increasing, occupied slots.
    ///
    /// Validation runs before reservation. Any failure returns the original
    /// allocator and leaves every slot intact. Only success replaces all slots
    /// with None. Unlike streaming collection, duplicates are rejected.
    pub fn try_from_sorted_slots_with_backend_in(
        input: &mut [Option<K>],
        allocator: A,
    ) -> Result<Self, SortedBuildError<A>>
    where
        K: Ord,
    {
        let map = BTreeMap::from_slots(input, allocator, |key| key, |key| (key, ()))?;
        Ok(Self { map })
    }

    /// Rebuilds the keys at or above the pivot in the supplied domain.
    /// Linear time. Both halves are reserved before consuming any keys.
    /// On failure the allocator is returned and the original set is intact.
    pub fn try_split_off_in<Q: Ord + ?Sized, A2: Release>(
        &mut self,
        pivot: &Q,
        right_allocator: A2,
    ) -> Result<BTreeSet<K, A2, B>, BuildInError<A2>>
    where
        K: Borrow<Q>,
    {
        self.map
            .try_split_off_in(pivot, right_allocator)
            .map(|map| BTreeSet { map })
    }

    /// Splits in linear time using a clone of this allocator. Errors preserve this set.
    pub fn try_split_off<Q: Ord + ?Sized>(&mut self, pivot: &Q) -> Result<Self, ReserveError>
    where
        K: Borrow<Q>,
        A: Clone,
    {
        self.map.try_split_off(pivot).map(|map| Self { map })
    }

    /// Moves the union into this domain and empties the other set in linear
    /// time and space. This set's equal keys survive. Errors preserve both sets;
    /// duplicate keys are destroyed only after commit, and may leak on unwind.
    pub fn try_append<A2: Release>(
        &mut self,
        other: &mut BTreeSet<K, A2, B>,
    ) -> Result<(), ReserveError>
    where
        K: Ord,
    {
        self.map.try_append(&mut other.map)
    }

    /// As try_split_off, but panics on reservation failure.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn split_off<Q: Ord + ?Sized>(&mut self, pivot: &Q) -> Self
    where
        K: Borrow<Q>,
        A: Clone,
    {
        PanicReport::or_raise(
            self.try_split_off(pivot),
            const { Site::new("BTreeSet::split_off") },
        )
    }

    /// As try_append, but panics on reservation failure.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn append<A2: Release>(&mut self, other: &mut BTreeSet<K, A2, B>)
    where
        K: Ord,
    {
        PanicReport::or_raise(
            self.try_append(other),
            const { Site::new("BTreeSet::append") },
        )
    }

    /// Removes all values while retaining the allocator handle.
    pub fn clear(&mut self) {
        self.map.clear();
    }

    /// Keeps values accepted by `predicate` and removes the rest without allocating.
    pub fn retain<F>(&mut self, mut predicate: F)
    where
        F: FnMut(&K) -> bool,
        K: Ord,
    {
        self.map.retain(|key, _| predicate(key));
    }

    /// Lazily removes values for which `predicate` returns `true`.
    pub fn extract_if<F>(&mut self, predicate: F) -> SetExtractIf<'_, K, A, F, B>
    where
        F: FnMut(&K) -> bool,
        K: Ord,
    {
        SetExtractIf {
            filter: self.map.filter(),
            predicate,
        }
    }

    /// Iterates over the distinct values in either set.
    pub fn union<'a, A2: Release, B2: Backend>(
        &'a self,
        other: &'a BTreeSet<K, A2, B2>,
    ) -> SetOperation<'a, K, B, B2>
    where
        K: Ord,
    {
        SetOperation::new(self.iter(), other.iter(), SetOperationKind::Union)
    }

    /// Iterates over values present in both sets.
    pub fn intersection<'a, A2: Release, B2: Backend>(
        &'a self,
        other: &'a BTreeSet<K, A2, B2>,
    ) -> SetOperation<'a, K, B, B2>
    where
        K: Ord,
    {
        SetOperation::new(self.iter(), other.iter(), SetOperationKind::Intersection)
    }

    /// Iterates over values present in this set and absent from `other`.
    pub fn difference<'a, A2: Release, B2: Backend>(
        &'a self,
        other: &'a BTreeSet<K, A2, B2>,
    ) -> SetOperation<'a, K, B, B2>
    where
        K: Ord,
    {
        SetOperation::new(self.iter(), other.iter(), SetOperationKind::Difference)
    }

    /// Iterates over values present in exactly one of the two sets.
    pub fn symmetric_difference<'a, A2: Release, B2: Backend>(
        &'a self,
        other: &'a BTreeSet<K, A2, B2>,
    ) -> SetOperation<'a, K, B, B2>
    where
        K: Ord,
    {
        SetOperation::new(
            self.iter(),
            other.iter(),
            SetOperationKind::SymmetricDifference,
        )
    }

    /// Reports whether every value in this set is also present in `other`.
    pub fn is_subset<A2: Release, B2: Backend>(&self, other: &BTreeSet<K, A2, B2>) -> bool
    where
        K: Ord,
    {
        let mut left = self.iter().peekable();
        let mut right = other.iter().peekable();
        loop {
            match (left.peek(), right.peek()) {
                (None, _) => return true,
                (Some(_), None) => return false,
                (Some(left_value), Some(right_value)) => match left_value.cmp(right_value) {
                    Ordering::Less => return false,
                    Ordering::Equal => {
                        left.next();
                        right.next();
                    }
                    Ordering::Greater => {
                        right.next();
                    }
                },
            }
        }
    }

    /// Reports whether the two sets have no values in common.
    pub fn is_disjoint<A2: Release, B2: Backend>(&self, other: &BTreeSet<K, A2, B2>) -> bool
    where
        K: Ord,
    {
        let mut left = self.iter().peekable();
        let mut right = other.iter().peekable();
        loop {
            match (left.peek(), right.peek()) {
                (None, _) | (_, None) => return true,
                (Some(left_value), Some(right_value)) => match left_value.cmp(right_value) {
                    Ordering::Less => {
                        left.next();
                    }
                    Ordering::Equal => return false,
                    Ordering::Greater => {
                        right.next();
                    }
                },
            }
        }
    }
}

impl<K, A: Release, B: Backend> IntoIterator for BTreeSet<K, A, B> {
    type Item = K;
    type IntoIter = SetIntoIter<K, A, B>;

    fn into_iter(self) -> Self::IntoIter {
        SetIntoIter::new(self.map.into_iter())
    }
}

impl<'a, K, A: Release, B: Backend> IntoIterator for &'a BTreeSet<K, A, B> {
    type Item = &'a K;
    type IntoIter = SetIter<'a, K, B>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<K, A: Release, B: Backend> Default for BTreeSet<K, A, B>
where
    A: Default,
{
    fn default() -> Self {
        Self::with_backend_in(A::default())
    }
}

#[cfg(feature = "panic-api")]
impl<K: Ord, A: Release, B: Backend> Extend<K> for BTreeSet<K, A, B> {
    #[track_caller]
    fn extend<I: IntoIterator<Item = K>>(&mut self, iter: I) {
        let mut iter = iter.into_iter();
        if let Err(error) = self.try_extend(&mut iter) {
            let report =
                PanicReport::new(const { Site::new("BTreeSet::extend") }, error.panic_cause());
            drop(error);
            drop(iter);
            report.raise();
        }
    }
}

#[cfg(feature = "panic-api")]
impl<K, A: Release, B: Backend> FromIterator<K> for BTreeSet<K, A, B>
where
    K: Ord,
    A: Default,
{
    #[track_caller]
    fn from_iter<I: IntoIterator<Item = K>>(iter: I) -> Self {
        PanicReport::or_raise(
            Self::try_from_iter_with_backend_in(iter, A::default()),
            const { Site::new("BTreeSet::from_iter") },
        )
    }
}

impl<K, A: Release, B: Backend> fmt::Debug for BTreeSet<K, A, B>
where
    K: fmt::Debug,
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_set().entries(self.iter()).finish()
    }
}

impl<K, A: Release, A2: Release, B: Backend, B2: Backend> PartialEq<BTreeSet<K, A2, B2>>
    for BTreeSet<K, A, B>
where
    K: PartialEq,
{
    fn eq(&self, other: &BTreeSet<K, A2, B2>) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl<K, A: Release, B: Backend> Eq for BTreeSet<K, A, B> where K: Eq {}

impl<K, A: Release, A2: Release, B: Backend, B2: Backend> PartialOrd<BTreeSet<K, A2, B2>>
    for BTreeSet<K, A, B>
where
    K: PartialOrd,
{
    fn partial_cmp(&self, other: &BTreeSet<K, A2, B2>) -> Option<Ordering> {
        self.iter().partial_cmp(other.iter())
    }
}

impl<K, A: Release, B: Backend> Ord for BTreeSet<K, A, B>
where
    K: Ord,
{
    fn cmp(&self, other: &Self) -> Ordering {
        self.iter().cmp(other.iter())
    }
}

impl<K, A: Release, B: Backend> Hash for BTreeSet<K, A, B>
where
    K: Hash,
{
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.len().hash(state);
        for value in self {
            value.hash(state);
        }
    }
}

impl<'a, K, A: Release, F, B: Backend> Iterator for SetExtractIf<'a, K, A, F, B>
where
    K: Ord,
    F: FnMut(&K) -> bool,
{
    type Item = K;

    fn next(&mut self) -> Option<Self::Item> {
        self.filter
            .next_match(|key, _| (self.predicate)(key))
            .map(|pair| pair.0)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.filter.size_hint()
    }
}

impl<K, A: Release, F, B: Backend> FusedIterator for SetExtractIf<'_, K, A, F, B>
where
    K: Ord,
    F: FnMut(&K) -> bool,
{
}

#[cfg(feature = "serde")]
impl<K, A, B> Serialize for BTreeSet<K, A, B>
where
    A: Release,
    B: Backend,
    K: Serialize,
{
    fn serialize<Out: Serializer>(&self, serializer: Out) -> Result<Out::Ok, Out::Error> {
        let mut output = serializer.serialize_seq(Some(self.len()))?;
        for value in self.iter() {
            output.serialize_element(value)?;
        }
        output.end()
    }
}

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
