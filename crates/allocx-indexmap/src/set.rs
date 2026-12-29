#[cfg(feature = "serde")]
use serde::{Serialize, Serializer};

use core::{
    borrow::Borrow,
    fmt::{self, Debug, Formatter},
    hash::{BuildHasher, Hash},
    iter::FusedIterator,
};

use allocx_core::{
    AllocatorAware, CollectError, NewIn, PushError, Release, ReserveError, TryExtend,
    TryFromIterIn, TryReserve, TryWithCapacityIn, typed::ReservePolicy,
};

use crate::{
    iter::{IntoIter, Iter},
    map::{IndexMap, InsertOutcome, RankError, StorageStats},
};

/// A set whose shared iteration follows the current dense order.
pub struct IndexSet<K, A: Release, S> {
    map: IndexMap<K, (), A, S>,
}

/// Whether a key was installed or returned as an equivalent duplicate.
#[derive(Debug, Eq, PartialEq)]
pub enum SetInsertOutcome<K> {
    /// New entry at the tail of the order.
    Inserted {
        /// Its current rank.
        rank: usize,
    },
    /// Equivalent key was already stored.
    Present {
        /// The rank of the original key.
        rank: usize,
        /// The unused key, returned without an implicit drop.
        unused_key: K,
    },
}

/// Ordered shared iteration over a set.
pub struct SetIter<'a, K> {
    inner: Iter<'a, K, ()>,
}

/// Ordered consuming iteration over a set.
pub struct SetIntoIter<K, A: Release> {
    inner: IntoIter<K, (), A>,
}

/// Recoverable construction with a partial set, rejected key and remaining input.
pub type SetBuildError<I, K, A, S> = CollectError<IndexSet<K, A, S>, K, I>;
type BuildResult<I, K, A, S> = Result<IndexSet<K, A, S>, SetBuildError<I, K, A, S>>;

impl<K, A: Release, S> IndexSet<K, A, S> {
    /// Creates an empty set in the chosen domain without allocating.
    pub fn with_hasher_in(builder: S, allocator: A) -> Self {
        Self {
            map: IndexMap::with_hasher_in(builder, allocator),
        }
    }

    /// Creates an empty set with an explicit insertion guarantee.
    pub fn try_with_capacity_and_hasher_in(
        capacity: usize,
        builder: S,
        allocator: A,
    ) -> Result<Self, ReserveError> {
        IndexMap::try_with_capacity_and_hasher_in(capacity, builder, allocator)
            .map(|map| Self { map })
    }

    /// Constructs an empty collection with the specified capacity, builder and allocator.
    ///
    /// # Panics
    /// Panics if the requested capacity cannot be reserved.
    /// For a recoverable error use [`Self::try_with_capacity_and_hasher_in`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn with_capacity_and_hasher_in(capacity: usize, builder: S, allocator: A) -> Self {
        if let Ok(value) = Self::try_with_capacity_and_hasher_in(capacity, builder, allocator) {
            return value;
        }
        panic!("IndexSet construction failed")
    }

    /// Returns the complete issuing endpoint.
    pub const fn allocator(&self) -> &A {
        self.map.allocator()
    }

    /// Borrows the chosen hash builder.
    pub const fn hasher(&self) -> &S {
        self.map.hasher()
    }

    /// Number of distinct live keys.
    pub const fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether there are no live keys.
    pub const fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Total live keys the current storage can guarantee without maintenance.
    pub fn insertion_capacity(&self) -> usize {
        self.map.insertion_capacity()
    }

    /// Guaranteed additional distinct keys.
    pub fn spare_insertions(&self) -> usize {
        self.map.spare_insertions()
    }

    /// Observes the two stores separately, not physical retention.
    pub fn storage_stats(&self) -> StorageStats {
        self.map.storage_stats()
    }

    /// Reserves space for additional distinct insertions, atomically on refusal.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.map.try_reserve(additional)
    }

    /// Ensures space for at least this many additional entries.
    ///
    /// # Panics
    /// Panics if the requested capacity cannot be reserved.
    /// For a recoverable error use [`Self::try_reserve`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn reserve(&mut self, additional: usize) {
        if self.try_reserve(additional).is_err() {
            panic!("IndexSet reservation failed");
        }
    }

    /// Chooses entry growth and authorization on the next issuance.
    pub fn try_reserve_with(
        &mut self,
        additional: usize,
        policy: ReservePolicy,
    ) -> Result<(), ReserveError> {
        self.map.try_reserve_with(additional, policy)
    }

    /// Borrows the key at a current rank.
    #[inline]
    pub fn get_at(&self, rank: usize) -> Option<&K> {
        self.map.get_at(rank).map(|(key, ())| key)
    }

    /// Removes at a rank, keeping the remaining relative order.
    pub fn shift_remove_at(&mut self, rank: usize) -> Option<K> {
        self.map.shift_remove_at(rank).map(|(key, ())| key)
    }

    /// Removes at a rank by using the key from the old last rank to fill it.
    pub fn swap_remove_at(&mut self, rank: usize) -> Option<K> {
        self.map.swap_remove_at(rank).map(|(key, ())| key)
    }

    /// Removes the last key.
    pub fn pop_last(&mut self) -> Option<K> {
        self.map.pop_last().map(|(key, ())| key)
    }

    /// Swaps two existing ranks without allocating.
    pub fn swap_ranks(&mut self, a: usize, b: usize) -> Result<(), RankError> {
        self.map.swap_ranks(a, b)
    }

    /// Removes all keys while retaining the backing storage.
    pub fn clear(&mut self) {
        self.map.clear();
    }

    /// Iterates in rank order.
    pub fn iter(&self) -> SetIter<'_, K> {
        SetIter {
            inner: self.map.iter(),
        }
    }

    /// Compares representatives in rank order rather than set membership alone.
    pub fn ordered_eq<B: Release, T>(&self, other: &IndexSet<K, B, T>) -> bool
    where
        K: PartialEq,
    {
        self.map.ordered_eq(&other.map)
    }
}

impl<K: Hash + Eq, A: Release, S: BuildHasher> IndexSet<K, A, S> {
    /// Returns the representative of an equivalent borrowed key.
    pub fn get<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&K>
    where
        K: Borrow<Q>,
    {
        self.get_at(self.map.rank_of(key)?)
    }

    /// Reports whether an equivalent key is present.
    pub fn contains<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.map.contains_key(key)
    }

    /// Returns the current rank of an equivalent key.
    pub fn rank_of<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
    {
        self.map.rank_of(key)
    }

    /// Removes by borrowed key, preserving other keys' relative order.
    pub fn shift_remove_key<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<K>
    where
        K: Borrow<Q>,
    {
        self.map.shift_remove_key(key).map(|(key, ())| key)
    }

    /// Removes by borrowed key, using the last key to fill the hole.
    pub fn swap_remove_key<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<K>
    where
        K: Borrow<Q>,
    {
        self.map.swap_remove_key(key).map(|(key, ())| key)
    }

    /// Appends a new key or returns the duplicate without changing its rank.
    #[inline]
    pub fn try_insert(&mut self, key: K) -> Result<SetInsertOutcome<K>, PushError<K>> {
        self.try_insert_with(key, ReservePolicy::grow())
    }

    /// Inserts using the supplied one-issuance policy when growth is needed.
    #[inline]
    pub fn try_insert_with(
        &mut self,
        key: K,
        policy: ReservePolicy,
    ) -> Result<SetInsertOutcome<K>, PushError<K>> {
        match self.map.try_insert_with(key, (), policy) {
            Ok(InsertOutcome::Inserted { rank }) => Ok(SetInsertOutcome::Inserted { rank }),
            Ok(InsertOutcome::Replaced {
                rank,
                unused_key,
                previous_value: (),
            }) => Ok(SetInsertOutcome::Present { rank, unused_key }),
            Err(error) => Err(PushError::new(error.error(), error.into_value().0)),
        }
    }

    /// Applies a stream, stopping at its first None or first resource refusal.
    pub fn try_extend<I: Iterator<Item = K>>(&mut self, input: &mut I) -> Result<(), PushError<K>> {
        for key in input {
            self.try_insert(key)?;
        }
        Ok(())
    }

    /// Convenience insertion for callers opting into panic on resource failure.
    #[cfg(feature = "panic-api")]
    pub fn insert(&mut self, key: K) -> SetInsertOutcome<K> {
        self.try_insert(key)
            .unwrap_or_else(|_| panic!("allocx: IndexSet insertion failed"))
    }
}

impl<K, A: Release, S> AllocatorAware for IndexSet<K, A, S> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        Self::allocator(self)
    }
}

impl<K, A: Release, S: Default> NewIn for IndexSet<K, A, S> {
    fn new_in(allocator: A) -> Self {
        Self::with_hasher_in(S::default(), allocator)
    }
}

impl<K, A: Release, S: Default> TryWithCapacityIn for IndexSet<K, A, S> {
    fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_and_hasher_in(capacity, S::default(), allocator)
    }
}

impl<K, A: Release, S> TryReserve for IndexSet<K, A, S> {
    fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        Self::try_reserve(self, additional)
    }
}

impl<K: Hash + Eq, A: Release, S: BuildHasher> TryExtend<K> for IndexSet<K, A, S> {
    fn try_extend<I: Iterator<Item = K>>(&mut self, input: &mut I) -> Result<(), PushError<K>> {
        Self::try_extend(self, input)
    }
}

impl<K: Hash + Eq, A: Release, S: BuildHasher + Default> TryFromIterIn for IndexSet<K, A, S> {
    type Item = K;
    type Error<I: Iterator<Item = K>> = SetBuildError<I, K, A, S>;

    fn try_from_iter_in<I: IntoIterator<Item = K>>(
        input: I,
        allocator: A,
    ) -> BuildResult<I::IntoIter, K, A, S> {
        let mut set = Self::new_in(allocator);
        let mut input = input.into_iter();
        match set.try_extend(&mut input) {
            Ok(()) => Ok(set),
            Err(e) => Err(CollectError::new(e.error(), set, e.into_value(), input)),
        }
    }
}

impl<K: Hash + Eq, A: Release, B: Release, S: BuildHasher, T: BuildHasher>
    PartialEq<IndexSet<K, B, T>> for IndexSet<K, A, S>
{
    fn eq(&self, other: &IndexSet<K, B, T>) -> bool {
        self.map == other.map
    }
}

impl<K: Hash + Eq, A: Release, S: BuildHasher> Eq for IndexSet<K, A, S> {}

impl<K: Debug, A: Release, S> Debug for IndexSet<K, A, S> {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        out.debug_set().entries(self).finish()
    }
}

impl<K> Clone for SetIter<'_, K> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<'a, K> Iterator for SetIter<'a, K> {
    type Item = &'a K;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(key, ())| key)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }

    fn count(self) -> usize {
        self.inner.len()
    }
}

impl<K> DoubleEndedIterator for SetIter<'_, K> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|(key, ())| key)
    }
}

impl<K> ExactSizeIterator for SetIter<'_, K> {}

impl<K> FusedIterator for SetIter<'_, K> {}

impl<K, A: Release> Iterator for SetIntoIter<K, A> {
    type Item = K;

    #[inline]
    fn next(&mut self) -> Option<K> {
        self.inner.next().map(|(key, ())| key)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<K, A: Release> DoubleEndedIterator for SetIntoIter<K, A> {
    #[inline]
    fn next_back(&mut self) -> Option<K> {
        self.inner.next_back().map(|(key, ())| key)
    }
}

impl<K, A: Release> ExactSizeIterator for SetIntoIter<K, A> {}

impl<K, A: Release> FusedIterator for SetIntoIter<K, A> {}

impl<'a, K, A: Release, S> IntoIterator for &'a IndexSet<K, A, S> {
    type Item = &'a K;
    type IntoIter = SetIter<'a, K>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<K, A: Release, S> IntoIterator for IndexSet<K, A, S> {
    type Item = K;
    type IntoIter = SetIntoIter<K, A>;

    fn into_iter(self) -> Self::IntoIter {
        SetIntoIter {
            inner: self.map.into_iter(),
        }
    }
}

#[cfg(feature = "panic-api")]
impl<K: Hash + Eq, A: Release, S: BuildHasher> Extend<K> for IndexSet<K, A, S> {
    fn extend<I: IntoIterator<Item = K>>(&mut self, input: I) {
        self.try_extend(&mut input.into_iter())
            .unwrap_or_else(|_| panic!("allocx: IndexSet extension failed"));
    }
}

#[cfg(feature = "panic-api")]
impl<K: Hash + Eq, A: Release + Default, S: BuildHasher + Default> FromIterator<K>
    for IndexSet<K, A, S>
{
    fn from_iter<I: IntoIterator<Item = K>>(input: I) -> Self {
        Self::try_from_iter_in(input, A::default())
            .unwrap_or_else(|_| panic!("allocx: IndexSet construction failed"))
    }
}

#[cfg(feature = "serde")]
impl<K: Serialize, A: Release, S> Serialize for IndexSet<K, A, S> {
    fn serialize<Out: Serializer>(&self, s: Out) -> Result<Out::Ok, Out::Error> {
        s.collect_seq(self.iter())
    }
}
