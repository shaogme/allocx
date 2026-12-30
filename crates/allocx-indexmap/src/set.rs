#[cfg(feature = "serde")]
use serde::{Serialize, Serializer};

use core::{
    fmt::{self, Debug, Formatter},
    hash::{BuildHasher, Hash},
    iter::FusedIterator,
    ops::Range,
};

use allocx_core::{
    AllocatorAware, CollectError, NewIn, PushError, Release, ReserveError, TryClone, TryCloneIn,
    TryExtend, TryFromIterIn, TryReserve, TryWithCapacityIn, typed::ReservePolicy,
};

use crate::{
    Entry, Equivalent, RangeError, Ranked,
    iter::{IntoIter, Keys},
    map::{IndexMap, InsertOutcome, RankError, StorageStats},
};

/// A set whose shared iteration follows the current dense order.
///
/// With `serde`, the wire form is a rank-ordered sequence, not a hash directory.
/// Decoding normally keeps the first equivalent representative; the seed can reject duplicates.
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
pub type SetIter<'a, K> = Keys<'a, K, ()>;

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
        match Self::try_with_capacity_and_hasher_in(capacity, builder, allocator) {
            Ok(value) => value,
            Err(error) => panic!("IndexSet construction failed: {error}"),
        }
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
        if let Err(error) = self.try_reserve(additional) {
            panic!("IndexSet reservation failed: {error}");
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

    /// Removes tombstones without allocating or changing the rank or capacity of the entry block.
    pub fn compact_tombstones(&mut self) -> usize {
        self.map.compact_tombstones()
    }

    /// Attempts to reduce both backing requests to those needed for the live keys.
    pub fn try_shrink_to_fit(&mut self) -> Result<(), ReserveError> {
        self.map.try_shrink_to_fit()
    }

    /// Attempts to shrink storage, keeping room for at least `floor` keys if already available.
    pub fn try_shrink_to(&mut self, floor: usize) -> Result<(), ReserveError> {
        self.map.try_shrink_to(floor)
    }

    /// Detaches all keys in rank order. Both storage blocks remain with the set.
    pub fn drain_all(
        &mut self,
    ) -> impl DoubleEndedIterator<Item = K> + ExactSizeIterator + FusedIterator + '_ {
        self.map.drain_all().map(|(key, ())| key)
    }

    /// Detaches a half-open range of ranks, preserving the order on both sides.
    pub fn drain_range(
        &mut self,
        range: Range<usize>,
    ) -> Result<
        impl DoubleEndedIterator<Item = K> + ExactSizeIterator + FusedIterator + '_,
        RangeError,
    > {
        self.map
            .drain_range(range)
            .map(|drain| drain.map(|(key, ())| key))
    }

    /// Keeps keys selected by the predicate in their original relative order.
    pub fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
        self.map.retain(|key, ()| keep(key));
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
        self.map.keys()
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
    pub fn get<Q: Hash + Equivalent<K> + ?Sized>(&self, key: &Q) -> Option<&K> {
        // Only the representative is requested; keep the result narrow even
        // if the full ranked projection would not inline across this boundary.
        self.get_at(self.map.rank_of(key)?)
    }

    /// Reports whether an equivalent key is present.
    pub fn contains<Q: Hash + Equivalent<K> + ?Sized>(&self, key: &Q) -> bool {
        self.map.contains_key(key)
    }

    /// Returns the current rank of an equivalent key.
    pub fn rank_of<Q: Hash + Equivalent<K> + ?Sized>(&self, key: &Q) -> Option<usize> {
        self.map.rank_of(key)
    }

    /// Removes by borrowed key, preserving other keys' relative order.
    pub fn shift_remove_key<Q: Hash + Equivalent<K> + ?Sized>(&mut self, key: &Q) -> Option<K> {
        self.map.shift_remove_key(key).map(|(key, ())| key)
    }

    /// Removes by borrowed key, using the last key to fill the hole.
    pub fn swap_remove_key<Q: Hash + Equivalent<K> + ?Sized>(&mut self, key: &Q) -> Option<K> {
        self.map.swap_remove_key(key).map(|(key, ())| key)
    }

    /// Reports the current rank and the stored representative in a single lookup.
    pub fn get_full<Q: Hash + Equivalent<K> + ?Sized>(&self, key: &Q) -> Option<Ranked<&K>> {
        self.map.get_full(key).map(|hit| Ranked {
            rank: hit.rank,
            item: hit.item.0,
        })
    }

    /// Removes the matched representative, returning its previous rank and preserving order.
    pub fn shift_remove_full<Q: Hash + Equivalent<K> + ?Sized>(
        &mut self,
        key: &Q,
    ) -> Option<Ranked<K>> {
        self.map.shift_remove_full(key).map(|hit| Ranked {
            rank: hit.rank,
            item: hit.item.0,
        })
    }

    /// Removes the matched representative, returning its previous rank and moving the last key into its place.
    pub fn swap_remove_full<Q: Hash + Equivalent<K> + ?Sized>(
        &mut self,
        key: &Q,
    ) -> Option<Ranked<K>> {
        self.map.swap_remove_full(key).map(|hit| Ranked {
            rank: hit.rank,
            item: hit.item.0,
        })
    }

    /// Replaces an equivalent representative at its existing rank, or appends a new key.
    /// Returns the former representative on replacement, or the original input on refusal.
    pub fn try_replace(&mut self, key: K) -> Result<Option<K>, PushError<K>> {
        match self.map.try_entry(key)? {
            Entry::Occupied(hit) => Ok(Some(hit.replace_key())),
            Entry::Vacant(vacant) => {
                vacant.insert(());
                Ok(None)
            }
        }
    }

    /// Visits keys shared with `other`, in this set's rank order.
    pub fn intersection<'a, B: Release, T: BuildHasher>(
        &'a self,
        other: &'a IndexSet<K, B, T>,
    ) -> impl DoubleEndedIterator<Item = &'a K> + FusedIterator + 'a {
        self.iter().filter(move |key| other.contains(*key))
    }

    /// Visits keys absent from `other`, in this set's rank order.
    pub fn difference<'a, B: Release, T: BuildHasher>(
        &'a self,
        other: &'a IndexSet<K, B, T>,
    ) -> impl DoubleEndedIterator<Item = &'a K> + FusedIterator + 'a {
        self.iter().filter(move |key| !other.contains(*key))
    }

    /// Visits this set in rank order, followed by unseen keys from `other` in its order.
    pub fn union<'a, B: Release, T: BuildHasher>(
        &'a self,
        other: &'a IndexSet<K, B, T>,
    ) -> impl DoubleEndedIterator<Item = &'a K> + FusedIterator + 'a {
        self.iter().chain(other.difference(self))
    }

    /// Tests membership against the other set's builder and directory.
    pub fn is_subset<B: Release, T: BuildHasher>(&self, other: &IndexSet<K, B, T>) -> bool {
        self.len() <= other.len() && self.iter().all(|key| other.contains(key))
    }

    /// Clones using a clone of the current allocator handle and builder.
    pub fn try_clone(&self) -> Result<Self, ReserveError>
    where
        K: Clone,
        S: Clone,
        A: Clone,
    {
        self.try_clone_in(self.allocator().clone())
    }

    /// Clones in rank order using a clone of the source builder and the selected allocator.
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<IndexSet<K, B, S>, ReserveError>
    where
        K: Clone,
        S: Clone,
    {
        self.map.try_clone_in(allocator).map(|map| IndexSet { map })
    }

    /// Clones in rank order, hashing the owned representatives with the specified target builder.
    pub fn try_clone_with_hasher_in<B: Release, T: BuildHasher>(
        &self,
        builder: T,
        allocator: B,
    ) -> Result<IndexSet<K, B, T>, ReserveError>
    where
        K: Clone,
    {
        self.map
            .try_clone_with_hasher_in(builder, allocator)
            .map(|map| IndexSet { map })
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
    #[track_caller]
    pub fn insert(&mut self, key: K) -> SetInsertOutcome<K> {
        match self.try_insert(key) {
            Ok(outcome) => outcome,
            Err(rejected) => {
                let cause = rejected.error();
                drop(rejected);
                panic!("IndexSet insertion failed: {cause}")
            }
        }
    }
}

impl<K, A: Release + Default, S: Default> Default for IndexSet<K, A, S> {
    fn default() -> Self {
        Self::with_hasher_in(S::default(), A::default())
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

impl<K: Hash + Eq + Clone, A: Release, S: BuildHasher + Clone> TryCloneIn for IndexSet<K, A, S> {
    type Cloned<D: Release> = IndexSet<K, D, S>;

    fn try_clone_in<D: Release>(&self, allocator: D) -> Result<Self::Cloned<D>, ReserveError> {
        Self::try_clone_in(self, allocator)
    }
}

impl<K: Hash + Eq + Clone, A: Release + Clone, S: BuildHasher + Clone> TryClone
    for IndexSet<K, A, S>
{
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, ReserveError> {
        Self::try_clone(self)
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

impl<K, A: Release> Iterator for SetIntoIter<K, A> {
    type Item = K;

    #[inline]
    fn next(&mut self) -> Option<K> {
        self.inner.next().map(|(key, ())| key)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }

    fn count(self) -> usize {
        self.inner.count()
    }
}

impl<K, A: Release> Debug for SetIntoIter<K, A> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetIntoIter")
            .field("remaining", &self.len())
            .finish()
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
    #[track_caller]
    fn extend<I: IntoIterator<Item = K>>(&mut self, input: I) {
        let mut input = input.into_iter();
        if let Err(rejected) = self.try_extend(&mut input) {
            let cause = rejected.error();
            drop(rejected);
            drop(input);
            panic!("IndexSet extension failed: {cause}");
        }
    }
}

#[cfg(feature = "panic-api")]
impl<K: Hash + Eq, A: Release + Default, S: BuildHasher + Default> FromIterator<K>
    for IndexSet<K, A, S>
{
    #[track_caller]
    fn from_iter<I: IntoIterator<Item = K>>(input: I) -> Self {
        match Self::try_from_iter_in(input, A::default()) {
            Ok(set) => set,
            Err(partial) => {
                let cause = partial.error();
                drop(partial);
                panic!("IndexSet construction failed: {cause}")
            }
        }
    }
}

#[cfg(feature = "serde")]
impl<K: Serialize, A: Release, S> Serialize for IndexSet<K, A, S> {
    fn serialize<Out: Serializer>(&self, s: Out) -> Result<Out::Ok, Out::Error> {
        s.collect_seq(self.iter())
    }
}
