#[cfg(feature = "serde")]
use serde::{Serialize, Serializer};

use core::{
    borrow::Borrow,
    fmt::{self, Debug, Formatter},
    hash::{BuildHasher, Hash},
    iter::FusedIterator,
    mem::replace,
};

use allocx_core::{
    AllocatorAware, CollectError, NewIn, PushError, Release, ReserveError, TryExtend,
    TryFromIterIn, TryReserve, TryWithCapacityIn, typed::ReservePolicy,
};

use crate::{
    directory::Search,
    iter::{IntoIter, Iter, IterMut},
    store::{Entry, Store},
};

/// A dictionary that iterates in its current dense order with O(1) rank access.
///
/// Even exclusive iteration does not hand out writable keys.
///
/// ```compile_fail,E0594
/// use allocx_core::Release;
/// use allocx_indexmap::IndexMap;
///
/// fn change_keys<A: Release, S>(map: &mut IndexMap<u32, u32, A, S>) {
///     for (key, _) in map {
///         *key = 3;
///     }
/// }
/// ```
pub struct IndexMap<K, V, A: Release, S> {
    store: Store<K, V, A>,
    builder: S,
}

/// Insertion does not silently drop either input or a replaced value.
#[derive(Debug, Eq, PartialEq)]
pub enum InsertOutcome<K, V> {
    /// The new pair was appended to the dense order.
    Inserted {
        /// Its rank after the append.
        rank: usize,
    },
    /// An equivalent key was already live.
    Replaced {
        /// The preserved rank of the original key.
        rank: usize,
        /// The incoming key, not installed.
        unused_key: K,
        /// The value that was replaced.
        previous_value: V,
    },
}

/// A rank that was out of bounds when the operation started.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RankError {
    /// The invalid input rank.
    pub rank: usize,
    /// The number of live entries.
    pub len: usize,
}

/// Requests and usable storage of the two independent backing blocks.
/// These are not physical retention or a process memory estimate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StorageStats {
    /// Exact current entry request.
    pub entry_requested_bytes: usize,
    /// Authorized entry bytes, including any incomplete last slot.
    pub entry_granted_bytes: usize,
    /// Number of complete authorized entry slots.
    pub entry_slots: usize,
    /// Exact request and authority for the directory.
    pub directory_bytes: usize,
    /// Physical directory lanes, including vacant lanes.
    pub directory_slots: usize,
    /// Lanes that do not terminate probes but no longer carry a live rank.
    pub tombstones: usize,
}

/// Recoverable construction with a partial map, rejected pair and remaining input.
pub type MapBuildError<I, K, V, A, S> = CollectError<IndexMap<K, V, A, S>, (K, V), I>;
type BuildResult<I, K, V, A, S> = Result<IndexMap<K, V, A, S>, MapBuildError<I, K, V, A, S>>;

impl<K, V, A: Release, S> IndexMap<K, V, A, S> {
    /// Creates an empty dictionary without asking the supplied allocator for storage.
    pub fn with_hasher_in(builder: S, allocator: A) -> Self {
        Self {
            store: Store::new(allocator),
            builder,
        }
    }

    /// Creates an empty dictionary with an explicit guarantee for insertions.
    /// On failure the new handles may be consumed.
    pub fn try_with_capacity_and_hasher_in(
        capacity: usize,
        builder: S,
        allocator: A,
    ) -> Result<Self, ReserveError> {
        let mut map = Self::with_hasher_in(builder, allocator);
        map.try_reserve_with(capacity, ReservePolicy::known())?;
        Ok(map)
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
        panic!("IndexMap construction failed")
    }

    /// Borrows the complete issuing endpoint.
    pub const fn allocator(&self) -> &A {
        self.store.entries().allocator()
    }

    /// Borrows the chosen builder; mutating its behavior can invalidate lookups.
    pub const fn hasher(&self) -> &S {
        &self.builder
    }

    /// Number of live entries.
    pub const fn len(&self) -> usize {
        self.store.entries().len()
    }

    /// Whether there are no live entries.
    pub const fn is_empty(&self) -> bool {
        self.store.entries().is_empty()
    }

    /// Total live entries the current blocks guarantee without another
    /// maintenance step. This is not the number of directory lanes.
    pub fn insertion_capacity(&self) -> usize {
        self.store.capacity()
    }

    /// Guaranteed distinct tail insertions with the current storage.
    pub fn spare_insertions(&self) -> usize {
        self.insertion_capacity() - self.len()
    }

    /// Observes both live allocations without extending their authority.
    pub fn storage_stats(&self) -> StorageStats {
        StorageStats {
            entry_requested_bytes: self.store.entries().requested_bytes(),
            entry_granted_bytes: self.store.entries().granted_bytes(),
            entry_slots: self.store.entries().usable_capacity(),
            directory_bytes: self.store.directory().requested_bytes(),
            directory_slots: self.store.directory().slots(),
            tombstones: self.store.directory().deleted(),
        }
    }

    /// Reserves room for this many consecutive distinct new pairs.
    /// A refusal leaves both backing blocks and their capacities unchanged.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve_with(additional, ReservePolicy::grow())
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
            panic!("IndexMap reservation failed");
        }
    }

    /// Selects growth and byte authority for a new entry block. The directory
    /// stays exact; extra bytes are capped by its post-reserve capacity.
    /// A sufficiently large existing grant is not renewed or narrowed.
    pub fn try_reserve_with(
        &mut self,
        additional: usize,
        policy: ReservePolicy,
    ) -> Result<(), ReserveError> {
        let required = self
            .len()
            .checked_add(additional)
            .ok_or(ReserveError::CapacityOverflow)?;
        if required > self.insertion_capacity() {
            self.store.try_grow(required, policy, None)?;
        }
        Ok(())
    }

    /// Borrows the pair at a current rank, not the pair with an integer key.
    #[inline]
    pub fn get_at(&self, rank: usize) -> Option<(&K, &V)> {
        self.store
            .entries()
            .as_slice()
            .get(rank)
            .map(|e| (&e.key, &e.value))
    }

    /// Borrows the value at this rank mutably without exposing its key for mutation.
    pub fn get_at_mut(&mut self, rank: usize) -> Option<(&K, &mut V)> {
        self.store
            .records_mut()
            .get_mut(rank)
            .map(|e| (&e.key, &mut e.value))
    }

    /// Removes at a rank, shifting all later entries one position earlier.
    pub fn shift_remove_at(&mut self, rank: usize) -> Option<(K, V)> {
        Some(self.store.remove::<true>(self.store.slot_at(rank)?, rank))
    }

    /// Removes at a rank, filling the hole with the old last entry.
    pub fn swap_remove_at(&mut self, rank: usize) -> Option<(K, V)> {
        Some(self.store.remove::<false>(self.store.slot_at(rank)?, rank))
    }

    /// Removes the last pair without changing the sequence of the others.
    pub fn pop_last(&mut self) -> Option<(K, V)> {
        self.swap_remove_at(self.len().checked_sub(1)?)
    }

    /// Swaps two existing ranks. A bad rank leaves both entries unchanged.
    pub fn swap_ranks(&mut self, a: usize, b: usize) -> Result<(), RankError> {
        let sa = self.store.slot_at(a).ok_or(RankError {
            rank: a,
            len: self.len(),
        })?;
        if a == b {
            return Ok(());
        }
        let sb = self.store.slot_at(b).ok_or(RankError {
            rank: b,
            len: self.len(),
        })?;
        self.store.swap_valid_ranks(a, b, sa, sb);
        Ok(())
    }

    /// Removes all pairs while retaining storage. Before any user destructor
    /// runs, all removed entries are detached from the visible map.
    pub fn clear(&mut self) {
        self.store.clear();
    }

    /// Iterates over live pairs in rank order.
    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter::new(self.store.entries().as_slice())
    }

    /// Iterates over keys and exclusive values in rank order.
    pub fn iter_mut(&mut self) -> IterMut<'_, K, V> {
        IterMut::new(self.store.records_mut())
    }

    /// Iterates over the keys in rank order.
    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &K> + ExactSizeIterator + FusedIterator {
        self.iter().map(|(key, _)| key)
    }

    /// Iterates over the values in rank order.
    pub fn values(
        &self,
    ) -> impl DoubleEndedIterator<Item = &V> + ExactSizeIterator + FusedIterator {
        self.iter().map(|(_, value)| value)
    }

    /// Compares the order and contents, not solely the abstract mapping.
    pub fn ordered_eq<B: Release, T>(&self, other: &IndexMap<K, V, B, T>) -> bool
    where
        K: PartialEq,
        V: PartialEq,
    {
        self.iter().eq(other.iter())
    }
}

impl<K: Hash + Eq, V, A: Release, S: BuildHasher> IndexMap<K, V, A, S> {
    #[inline]
    fn search<const VACANT: bool, Q: Hash + Eq + ?Sized>(&self, hash: u64, key: &Q) -> Search
    where
        K: Borrow<Q>,
    {
        let entries = self.store.entries().as_slice();
        self.store.directory().search::<VACANT>(hash, |rank| {
            let entry = &entries[rank];
            entry.hash == hash && key == entry.key.borrow()
        })
    }

    #[inline]
    fn lookup<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<(usize, usize)>
    where
        K: Borrow<Q>,
    {
        match self.search::<false, _>(self.builder.hash_one(key), key) {
            Search::Hit { slot, rank } => Some((slot, rank)),
            Search::Miss(_) => None,
        }
    }

    /// Finds the value associated with a key or its borrowed form.
    #[inline]
    pub fn get<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.lookup(key)
            .map(|(_, rank)| &self.store.entries().as_slice()[rank].value)
    }

    /// Mutably borrows the value associated with a key.
    pub fn get_mut<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        let (_, rank) = self.lookup(key)?;
        Some(&mut self.store.records_mut()[rank].value)
    }

    /// Returns whether an equivalent key is present.
    pub fn contains_key<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.lookup(key).is_some()
    }

    /// Returns the key's current rank.
    pub fn rank_of<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
    {
        self.lookup(key).map(|(_, rank)| rank)
    }

    /// Deletes the equivalent key, preserving the order of the other pairs.
    pub fn shift_remove_key<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
    {
        let (slot, rank) = self.lookup(key)?;
        Some(self.store.remove::<true>(slot, rank))
    }

    /// Deletes the equivalent key, filling its rank with the old last pair.
    pub fn swap_remove_key<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
    {
        let (slot, rank) = self.lookup(key)?;
        Some(self.store.remove::<false>(slot, rank))
    }

    /// Appends a new key or replaces only the value at an existing rank.
    /// On ordinary refusal, returns both uncommitted inputs.
    #[inline]
    pub fn try_insert(
        &mut self,
        key: K,
        value: V,
    ) -> Result<InsertOutcome<K, V>, PushError<(K, V)>> {
        self.try_insert_with(key, value, ReservePolicy::grow())
    }

    /// Selects one acquisition policy if this insertion needs an entry block.
    /// A duplicate updates without allocating or consulting the policy.
    #[inline]
    pub fn try_insert_with(
        &mut self,
        key: K,
        value: V,
        policy: ReservePolicy,
    ) -> Result<InsertOutcome<K, V>, PushError<(K, V)>> {
        let hash = self.builder.hash_one(&key);
        let vacancy = match self.search::<true, _>(hash, &key) {
            Search::Hit { rank, .. } => {
                let previous_value = replace(&mut self.store.records_mut()[rank].value, value);
                return Ok(InsertOutcome::Replaced {
                    rank,
                    unused_key: key,
                    previous_value,
                });
            }
            Search::Miss(vacancy) => vacancy,
        };
        let entry = Entry { hash, key, value };
        if let Some(slot) = vacancy
            && self.len() < self.insertion_capacity()
        {
            return Ok(InsertOutcome::Inserted {
                rank: self.store.append(slot, entry),
            });
        }
        self.grow_and_insert(entry, policy)
    }

    #[cold]
    #[inline(never)]
    fn grow_and_insert(
        &mut self,
        entry: Entry<K, V>,
        policy: ReservePolicy,
    ) -> Result<InsertOutcome<K, V>, PushError<(K, V)>> {
        let result = self
            .len()
            .checked_add(1)
            .ok_or(ReserveError::CapacityOverflow)
            .and_then(|required| self.store.try_grow(required, policy, Some(entry.hash)));
        match result {
            Ok(Some(slot)) => Ok(InsertOutcome::Inserted {
                rank: self.store.append(slot, entry),
            }),
            Ok(None) => missing_append_slot(),
            Err(error) => Err(PushError::new(error, (entry.key, entry.value))),
        }
    }

    /// Appends a stream, returning the first rejected pair without replaying
    /// committed insertions or replacements. Stops at the first None.
    pub fn try_extend<I: Iterator<Item = (K, V)>>(
        &mut self,
        input: &mut I,
    ) -> Result<(), PushError<(K, V)>> {
        for (key, value) in input {
            self.try_insert(key, value)?;
        }
        Ok(())
    }

    /// Convenience insertion for callers opting into panic on resource failure.
    #[cfg(feature = "panic-api")]
    pub fn insert(&mut self, key: K, value: V) -> InsertOutcome<K, V> {
        self.try_insert(key, value)
            .unwrap_or_else(|_| panic!("allocx: IndexMap insertion failed"))
    }
}

impl<K, V, A: Release, S> AllocatorAware for IndexMap<K, V, A, S> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        Self::allocator(self)
    }
}

impl<K, V, A: Release, S: Default> NewIn for IndexMap<K, V, A, S> {
    fn new_in(allocator: A) -> Self {
        Self::with_hasher_in(S::default(), allocator)
    }
}

impl<K, V, A: Release, S: Default> TryWithCapacityIn for IndexMap<K, V, A, S> {
    fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_and_hasher_in(capacity, S::default(), allocator)
    }
}

impl<K, V, A: Release, S> TryReserve for IndexMap<K, V, A, S> {
    fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        Self::try_reserve(self, additional)
    }
}

impl<K: Hash + Eq, V, A: Release, S: BuildHasher> TryExtend<(K, V)> for IndexMap<K, V, A, S> {
    fn try_extend<I: Iterator<Item = (K, V)>>(
        &mut self,
        input: &mut I,
    ) -> Result<(), PushError<(K, V)>> {
        Self::try_extend(self, input)
    }
}

impl<K: Hash + Eq, V, A: Release, S: BuildHasher + Default> TryFromIterIn for IndexMap<K, V, A, S> {
    type Item = (K, V);
    type Error<I: Iterator<Item = (K, V)>> = MapBuildError<I, K, V, A, S>;

    fn try_from_iter_in<I: IntoIterator<Item = Self::Item>>(
        input: I,
        allocator: A,
    ) -> BuildResult<I::IntoIter, K, V, A, S> {
        let mut map = Self::new_in(allocator);
        let mut input = input.into_iter();
        match map.try_extend(&mut input) {
            Ok(()) => Ok(map),
            Err(e) => Err(CollectError::new(e.error(), map, e.into_value(), input)),
        }
    }
}

impl<K: Debug, V: Debug, A: Release, S> Debug for IndexMap<K, V, A, S> {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        out.debug_map().entries(self).finish()
    }
}

impl<K: Hash + Eq, V: PartialEq, A: Release, S: BuildHasher, B: Release, T: BuildHasher>
    PartialEq<IndexMap<K, V, B, T>> for IndexMap<K, V, A, S>
{
    fn eq(&self, other: &IndexMap<K, V, B, T>) -> bool {
        self.len() == other.len()
            && self
                .iter()
                .all(|(key, value)| other.get(key) == Some(value))
    }
}

impl<K: Hash + Eq, V: Eq, A: Release, S: BuildHasher> Eq for IndexMap<K, V, A, S> {}

impl<'a, K, V, A: Release, S> IntoIterator for &'a IndexMap<K, V, A, S> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, K, V, A: Release, S> IntoIterator for &'a mut IndexMap<K, V, A, S> {
    type Item = (&'a K, &'a mut V);
    type IntoIter = IterMut<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<K, V, A: Release, S> IntoIterator for IndexMap<K, V, A, S> {
    type Item = (K, V);
    type IntoIter = IntoIter<K, V, A>;

    fn into_iter(self) -> Self::IntoIter {
        IntoIter::new(self.store.into_entries().into_remainder())
    }
}

#[cfg(feature = "panic-api")]
impl<K: Hash + Eq, V, A: Release, S: BuildHasher> Extend<(K, V)> for IndexMap<K, V, A, S> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, input: I) {
        self.try_extend(&mut input.into_iter())
            .unwrap_or_else(|_| panic!("allocx: IndexMap extension failed"));
    }
}

#[cfg(feature = "panic-api")]
impl<K: Hash + Eq, V, A: Release + Default, S: BuildHasher + Default> FromIterator<(K, V)>
    for IndexMap<K, V, A, S>
{
    fn from_iter<I: IntoIterator<Item = (K, V)>>(input: I) -> Self {
        Self::try_from_iter_in(input, A::default())
            .unwrap_or_else(|_| panic!("allocx: IndexMap construction failed"))
    }
}

#[cold]
fn missing_append_slot() -> ! {
    panic!("IndexMap append reservation omitted its slot")
}

#[cfg(feature = "serde")]
impl<K: Serialize, V: Serialize, A: Release, S> Serialize for IndexMap<K, V, A, S> {
    fn serialize<Out: Serializer>(&self, s: Out) -> Result<Out::Ok, Out::Error> {
        s.collect_seq(self.iter())
    }
}
