mod iter;

pub use self::iter::{SetIntoIter, SetIter, SetOperation, SetRange};

use core::{
    borrow::Borrow,
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
    iter::FusedIterator,
    ops::RangeBounds,
};

use allocx_core::BuildInError;
use allocx_core::{
    AllocatorAware, CollectError, CollectParts, NewIn, PushError, Release, ReserveError, TryClone,
    TryCloneIn, TryExtend, TryFromIterIn,
};

use crate::{
    build::SortedBuildError,
    map::{BPlusTreeMap, InsertOutcome, RangeError},
    set::iter::SetOperationKind,
};

#[cfg(feature = "diagnostics")]
use crate::diagnostics::BPlusTreeStructure;

#[cfg(feature = "panic-api")]
use core::iter::{Extend, FromIterator};

/// The result of inserting a value into a B+ tree set.
#[derive(Debug)]
pub enum SetInsertOutcome<K> {
    /// The value was absent and was inserted.
    Inserted,
    /// An equal value was already present; this variant returns the unused input.
    AlreadyPresent(K),
}

/// A failed B+ set insertion that retains the input value.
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

/// An ordered set that reuses B+ map leaves for its values.
pub struct BPlusTreeSet<K, A: Release> {
    map: BPlusTreeMap<K, (), A>,
}

/// Collection failure retaining the committed set, rejected item and input tail.
pub type TryFromIterError<I, K, A> = CollectError<BPlusTreeSet<K, A>, K, I>;
/// Named resources recovered from a failed set build.
pub type TryFromIterErrorParts<I, K, A> = CollectParts<BPlusTreeSet<K, A>, K, I>;

/// A mutable iterator that removes matching values from its borrowed set.
pub struct SetExtractIf<'a, K, A: Release, F> {
    set: &'a mut BPlusTreeSet<K, A>,
    predicate: F,
    index: usize,
    finished: bool,
}

impl<K, A: Release> AllocatorAware for BPlusTreeSet<K, A> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<K: Clone, A: Release> TryCloneIn for BPlusTreeSet<K, A> {
    type Cloned<B: Release> = BPlusTreeSet<K, B>;

    fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Self::Cloned<B>, ReserveError> {
        self.clone_storage_in(allocator)
    }
}

impl<K: Clone, A: Release + Clone> TryClone for BPlusTreeSet<K, A> {
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        <Self as TryCloneIn>::try_clone_in(self, self.allocator().clone())
    }
}

impl<K, A: Release> NewIn for BPlusTreeSet<K, A> {
    fn new_in(allocator: A) -> Self {
        Self::new_in(allocator)
    }
}

impl<K: Ord, A: Release> TryExtend<K> for BPlusTreeSet<K, A> {
    fn try_extend<I: Iterator<Item = K>>(&mut self, input: &mut I) -> Result<(), PushError<K>> {
        BPlusTreeSet::try_extend(self, input)
    }
}

impl<K: Ord, A: Release> TryFromIterIn for BPlusTreeSet<K, A> {
    type Item = K;
    type Error<I: Iterator<Item = Self::Item>> = TryFromIterError<I, K, A>;

    fn try_from_iter_in<I: IntoIterator<Item = Self::Item>>(
        input: I,
        allocator: A,
    ) -> Result<Self, Self::Error<I::IntoIter>> {
        let mut set = Self::new_in(allocator);
        let mut remaining = input.into_iter();
        if let Err(error) = set.try_extend(&mut remaining) {
            return Err(TryFromIterError::new(
                error.error(),
                set,
                error.into_value(),
                remaining,
            ));
        }
        Ok(set)
    }
}

impl<K, A: Release> BPlusTreeSet<K, A> {
    /// Creates an empty set without requesting node storage.
    pub fn new_in(allocator: A) -> Self {
        Self {
            map: BPlusTreeMap::new_in(allocator),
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
    pub fn diagnostic_structure(&self) -> BPlusTreeStructure {
        self.map.diagnostic_structure()
    }

    /// Builds a set from an iterator using a fresh default allocator handle.
    pub fn try_from_iter<I>(items: I) -> Result<Self, TryFromIterError<I::IntoIter, K, A>>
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
    ) -> Result<Self, TryFromIterError<I::IntoIter, K, A>>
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
    pub fn iter(&self) -> SetIter<'_, K> {
        SetIter::new(self.map.iter())
    }

    /// Returns an iterator over values within bounds, in sorted order.
    pub fn try_range<Q, R>(&self, bounds: R) -> Result<SetRange<'_, K>, RangeError>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
        R: RangeBounds<Q>,
    {
        Ok(SetRange::new(self.map.try_range(bounds)?))
    }

    /// Clones the set into a new explicitly supplied allocator domain.
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<BPlusTreeSet<K, B>, ReserveError>
    where
        K: Clone,
    {
        <Self as TryCloneIn>::try_clone_in(self, allocator)
    }

    fn clone_storage_in<B: Release>(&self, allocator: B) -> Result<BPlusTreeSet<K, B>, ReserveError>
    where
        K: Clone,
    {
        Ok(BPlusTreeSet {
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
    pub fn try_from_sorted_slots_in(
        input: &mut [Option<K>],
        allocator: A,
    ) -> Result<Self, SortedBuildError<A>>
    where
        K: Ord,
    {
        let map = BPlusTreeMap::from_slots(input, allocator, |key| key, |key| (key, ()))?;
        Ok(Self { map })
    }

    /// Rebuilds the keys at or above the pivot in the supplied domain.
    /// Linear time. Both halves are reserved before consuming any keys.
    /// On failure the allocator is returned and the original set is intact.
    pub fn try_split_off_in<Q: Ord + ?Sized, B: Release>(
        &mut self,
        pivot: &Q,
        right_allocator: B,
    ) -> Result<BPlusTreeSet<K, B>, BuildInError<B>>
    where
        K: Borrow<Q>,
    {
        self.map
            .try_split_off_in(pivot, right_allocator)
            .map(|map| BPlusTreeSet { map })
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
    pub fn try_append<B: Release>(
        &mut self,
        other: &mut BPlusTreeSet<K, B>,
    ) -> Result<(), ReserveError>
    where
        K: Ord,
    {
        self.map.try_append(&mut other.map)
    }

    /// As try_split_off, but panics on reservation failure.
    #[cfg(feature = "panic-api")]
    pub fn split_off<Q: Ord + ?Sized>(&mut self, pivot: &Q) -> Self
    where
        K: Borrow<Q>,
        A: Clone,
    {
        self.try_split_off(pivot)
            .expect("set split allocation failed")
    }

    /// As try_append, but panics on reservation failure.
    #[cfg(feature = "panic-api")]
    pub fn append<B: Release>(&mut self, other: &mut BPlusTreeSet<K, B>)
    where
        K: Ord,
    {
        self.try_append(other)
            .expect("set append allocation failed")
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
    pub fn extract_if<F>(&mut self, predicate: F) -> SetExtractIf<'_, K, A, F>
    where
        F: FnMut(&K) -> bool,
        K: Ord,
    {
        SetExtractIf {
            set: self,
            predicate,
            index: 0,
            finished: false,
        }
    }

    /// Iterates over the distinct values in either set.
    pub fn union<'a, B: Release>(&'a self, other: &'a BPlusTreeSet<K, B>) -> SetOperation<'a, K>
    where
        K: Ord,
    {
        SetOperation::new(self.iter(), other.iter(), SetOperationKind::Union)
    }

    /// Iterates over values present in both sets.
    pub fn intersection<'a, B: Release>(
        &'a self,
        other: &'a BPlusTreeSet<K, B>,
    ) -> SetOperation<'a, K>
    where
        K: Ord,
    {
        SetOperation::new(self.iter(), other.iter(), SetOperationKind::Intersection)
    }

    /// Iterates over values present in this set and absent from `other`.
    pub fn difference<'a, B: Release>(
        &'a self,
        other: &'a BPlusTreeSet<K, B>,
    ) -> SetOperation<'a, K>
    where
        K: Ord,
    {
        SetOperation::new(self.iter(), other.iter(), SetOperationKind::Difference)
    }

    /// Iterates over values present in exactly one of the two sets.
    pub fn symmetric_difference<'a, B: Release>(
        &'a self,
        other: &'a BPlusTreeSet<K, B>,
    ) -> SetOperation<'a, K>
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
    pub fn is_subset<B: Release>(&self, other: &BPlusTreeSet<K, B>) -> bool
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
    pub fn is_disjoint<B: Release>(&self, other: &BPlusTreeSet<K, B>) -> bool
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

impl<K, A: Release> IntoIterator for BPlusTreeSet<K, A> {
    type Item = K;
    type IntoIter = SetIntoIter<K, A>;

    fn into_iter(self) -> Self::IntoIter {
        SetIntoIter::new(self.map.into_iter())
    }
}

impl<'a, K, A: Release> IntoIterator for &'a BPlusTreeSet<K, A> {
    type Item = &'a K;
    type IntoIter = SetIter<'a, K>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<K, A: Release> Default for BPlusTreeSet<K, A>
where
    A: Default,
{
    fn default() -> Self {
        Self::new_in(A::default())
    }
}

#[cfg(feature = "panic-api")]
impl<K: Ord, A: Release> Extend<K> for BPlusTreeSet<K, A> {
    fn extend<I: IntoIterator<Item = K>>(&mut self, iter: I) {
        let mut input = iter.into_iter();
        if let Err(error) = self.try_extend(&mut input) {
            drop(error);
            panic!("B+ tree set extension failed to allocate a node");
        }
    }
}

#[cfg(feature = "panic-api")]
impl<K, A: Release> FromIterator<K> for BPlusTreeSet<K, A>
where
    K: Ord,
    A: Default,
{
    fn from_iter<I: IntoIterator<Item = K>>(iter: I) -> Self {
        match Self::try_from_iter(iter) {
            Ok(set) => set,
            Err(error) => {
                drop(error);
                panic!("B+ tree set construction failed to allocate a node");
            }
        }
    }
}

impl<K, A: Release> fmt::Debug for BPlusTreeSet<K, A>
where
    K: fmt::Debug,
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_set().entries(self.iter()).finish()
    }
}

impl<K, A: Release, B: Release> PartialEq<BPlusTreeSet<K, B>> for BPlusTreeSet<K, A>
where
    K: PartialEq,
{
    fn eq(&self, other: &BPlusTreeSet<K, B>) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl<K, A: Release> Eq for BPlusTreeSet<K, A> where K: Eq {}

impl<K, A: Release, B: Release> PartialOrd<BPlusTreeSet<K, B>> for BPlusTreeSet<K, A>
where
    K: PartialOrd,
{
    fn partial_cmp(&self, other: &BPlusTreeSet<K, B>) -> Option<Ordering> {
        self.iter().partial_cmp(other.iter())
    }
}

impl<K, A: Release> Ord for BPlusTreeSet<K, A>
where
    K: Ord,
{
    fn cmp(&self, other: &Self) -> Ordering {
        self.iter().cmp(other.iter())
    }
}

impl<K, A: Release> Hash for BPlusTreeSet<K, A>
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

impl<'a, K, A: Release, F> Iterator for SetExtractIf<'a, K, A, F>
where
    K: Ord,
    F: FnMut(&K) -> bool,
{
    type Item = K;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        loop {
            if self.index >= self.set.len() {
                self.finished = true;
                return None;
            }
            let index = self.index;
            let remove_key = {
                let mut iter = self.set.map.iter_mut();
                let Some((key, _)) = iter.nth(index) else {
                    self.finished = true;
                    return None;
                };
                (self.predicate)(key).then_some(key as *const K)
            };
            if let Some(key) = remove_key {
                // SAFETY: The iterator borrow ended and the selected key is still in the set.
                if let Some((value, ())) = unsafe { self.set.map.remove_entry_by_pointer(key) } {
                    return Some(value);
                }
                self.finished = true;
                return None;
            }
            self.index += 1;
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.set.len().saturating_sub(self.index)))
    }
}

impl<K, A: Release, F> FusedIterator for SetExtractIf<'_, K, A, F>
where
    K: Ord,
    F: FnMut(&K) -> bool,
{
}
