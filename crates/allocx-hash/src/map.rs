use core::{
    borrow::Borrow,
    fmt,
    hash::{BuildHasher, Hash},
    iter::FusedIterator,
    mem::replace,
};

use allocx_core::{
    AllocatorAware, BuildError, CollectError, PushError, Release, ReserveError, TryClone,
    TryCloneIn, TryExtend, TryFromIterIn, TryReserve,
};

use crate::{
    backend::{Backend, Cursor, Hit, Search, Swiss},
    entry::{Entry, TryEntryError},
    iter::{IntoIter, Iter, IterMut, Keys, Values, ValuesMut},
    storage::{DuplicateHit, Table},
};

#[cfg(feature = "diagnostics")]
use crate::backend::{Diagnostics, Probe};

#[cfg(feature = "panic-api")]
use core::ops::Index;

/// What happened to the two inputs of an insertion.
#[derive(Debug, Eq, PartialEq)]
pub enum InsertOutcome<K, V> {
    /// The table now owns both inputs.
    Inserted,
    /// An equivalent key was already stored.
    Replaced {
        /// The incoming equal key, not installed.
        unused_key: K,
        /// The value replaced by the input.
        old_value: V,
    },
}

/// Uncommitted inputs and the reason allocation or sizing failed.
#[derive(Debug)]
pub struct MapInsertError<K, V> {
    failure: PushError<(K, V)>,
}

/// An unordered, fallible dictionary in the caller's allocation domain.
///
/// Use an explicit backend annotation (e.g. `HashMap::<u32,u64,_,_>`) for
/// Swiss, or the `ChainedMap` alias for experimental tiny pointers.
pub struct HashMap<K, V, A: Release, S, B: Backend<K> = Swiss> {
    table: Table<K, V, A, B>,
    builder: S,
}

/// A recoverable constructor failure with its prefix, rejected pair and tail.
pub type MapTryFromIterError<I, K, V, A, S, B = Swiss> =
    CollectError<HashMap<K, V, A, S, B>, (K, V), I>;
type BuildResult<M, K, V, I> = Result<M, CollectError<M, (K, V), I>>;

/// A lazy filter. Dropping it leaves all unvisited entries in place.
pub struct ExtractIf<'a, K, V, A: Release, S, F, B: Backend<K> = Swiss> {
    map: &'a mut HashMap<K, V, A, S, B>,
    cursor: Cursor,
    predicate: F,
}

impl<K, V> MapInsertError<K, V> {
    pub(crate) fn from_pair((error, pair): (ReserveError, (K, V))) -> Self {
        Self {
            failure: PushError::new(error, pair),
        }
    }

    /// Returns the capacity or allocation error without losing its cause.
    pub fn error(&self) -> ReserveError {
        self.failure.error()
    }

    /// Returns both uncommitted inputs.
    pub fn into_inputs(self) -> (K, V) {
        self.failure.into_value()
    }
}

impl<K, V, A: Release, S, B: Backend<K>> HashMap<K, V, A, S, B> {
    /// Creates an empty table without allocating.
    pub fn with_hasher_in(builder: S, allocator: A) -> Self
    where
        S: BuildHasher,
    {
        Self {
            table: Table::empty(allocator),
            builder,
        }
    }

    /// Preallocates space for at least n entries, or recovers both handles.
    pub fn try_with_capacity_and_hasher_in(
        n: usize,
        builder: S,
        allocator: A,
    ) -> Result<Self, BuildError<S, A>>
    where
        S: BuildHasher,
    {
        match Table::with_capacity(n, allocator) {
            Ok(table) => Ok(Self { table, builder }),
            Err((error, allocator)) => Err(BuildError::new(error, builder, allocator)),
        }
    }

    /// Borrows the allocator without cloning it.
    pub fn allocator(&self) -> &A {
        self.table.allocator()
    }

    /// Borrows the builder used by this table.
    pub fn hasher(&self) -> &S {
        &self.builder
    }

    /// Number of live pairs.
    pub fn len(&self) -> usize {
        self.table.len()
    }

    /// Whether there are no stored pairs.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Guaranteed total entries for consecutive insertions. Deleting a key may
    /// leave a tombstone and reduce this bound, but never the remaining guarantee.
    pub fn capacity(&self) -> usize {
        self.table.capacity()
    }

    /// Drops all entries and retains the backing block on normal return.
    pub fn clear(&mut self) {
        self.table.clear();
    }

    /// Borrows live pairs in unspecified order.
    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter::new(self.table.view(), self.len())
    }

    /// Mutably borrows live values, without granting mutable access to keys.
    pub fn iter_mut(&mut self) -> IterMut<'_, K, V> {
        let n = self.len();
        IterMut::new(self.table.view_mut(), n)
    }

    /// Borrows live keys.
    pub fn keys(&self) -> Keys<'_, K, V> {
        self.iter().keys()
    }

    /// Borrows live values.
    pub fn values(&self) -> Values<'_, K, V> {
        self.iter().values()
    }

    /// Mutably borrows live values.
    pub fn values_mut(&mut self) -> ValuesMut<'_, K, V> {
        self.iter_mut().values()
    }

    /// Lazily removes matching entries. On predicate panic the current entry remains.
    pub fn extract_if<F: FnMut(&K, &mut V) -> bool>(
        &mut self,
        predicate: F,
    ) -> ExtractIf<'_, K, V, A, S, F, B> {
        ExtractIf {
            map: self,
            cursor: Cursor::default(),
            predicate,
        }
    }

    /// Keeps only matching entries without allocating.
    pub fn retain(&mut self, mut predicate: impl FnMut(&K, &mut V) -> bool) {
        self.extract_if(|k, v| !predicate(k, v)).for_each(drop);
    }

    pub(crate) fn extract_next(
        &mut self,
        cursor: &mut Cursor,
        mut predicate: impl FnMut(&K, &mut V) -> bool,
    ) -> Option<(K, V)> {
        while let Some(hit) = self.table.cursor_hit(cursor) {
            let (k, v) = self.table.pair_mut(hit.slot);
            if predicate(k, v) {
                // SAFETY: The callback had no access to table structure. The
                // cursor revisits a Chained replacement before following its link.
                return Some(unsafe { self.table.remove(hit) });
            }
            self.table.keep(cursor, hit);
        }
        None
    }

    /// Replays one lookup without changing the table, recording logical work.
    #[cfg(feature = "diagnostics")]
    pub fn probe<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Probe
    where
        K: Borrow<Q>,
        S: BuildHasher,
    {
        self.table
            .probe(self.builder.hash_one(key), |k| k.borrow() == key)
    }

    /// Returns a structural snapshot, possibly traversing all chains.
    #[cfg(feature = "diagnostics")]
    pub fn diagnostics(&self) -> Diagnostics {
        self.table.diagnostics()
    }
}

impl<K, V, A: Release, S: BuildHasher, B: Backend<K>> HashMap<K, V, A, S, B> {
    fn lookup<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<Hit>
    where
        K: Borrow<Q>,
    {
        let hash = self.builder.hash_one(key);
        match self.table.find(hash, |k| k.borrow() == key) {
            Search::Occupied(hit) => Some(hit),
            Search::Vacant(_) => None,
        }
    }

    /// Borrows the matching value by an equivalent borrowed key.
    pub fn get<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.get_key_value(key).map(|(_, v)| v)
    }

    /// Looks up a small batch in request order, including repeats and misses.
    ///
    /// Like calling [`get`](Self::get) once per key; an empty batch hashes nothing.
    /// The table does not allocate. Stack use is O(N); chunk large inputs.
    pub fn get_many<Q: Hash + Eq + ?Sized, const N: usize>(&self, keys: [&Q; N]) -> [Option<&V>; N]
    where
        K: Borrow<Q>,
    {
        keys.map(|key| self.get(key))
    }

    /// Borrows the original stored key and value.
    pub fn get_key_value<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
    {
        Some(self.table.pair(self.lookup(key)?.slot))
    }

    /// Tests membership using a borrowed key.
    pub fn contains_key<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.lookup(key).is_some()
    }

    /// Mutably borrows the stored value.
    pub fn get_mut<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        let i = self.lookup(key)?.slot;
        Some(self.table.pair_mut(i).1)
    }

    /// Mutably borrows distinct hits in request order. Repeated misses are fine.
    ///
    /// All lookups run before any mutable value is borrowed. If a callback
    /// panics, the table has made no edits. [`DuplicateHit`] identifies the
    /// first repeated hit in input order and the earlier request it repeats.
    /// No table allocation; O(N) stack and O(N²) slot checks for small batches.
    /// An empty batch hashes nothing.
    ///
    /// ```
    /// use allocx_hash::{DuplicateHit, HashMap};
    /// use allocx_core::Release;
    /// use core::{hash::BuildHasher, mem::swap};
    ///
    /// fn swap_values<A: Release, S: BuildHasher>(
    ///     map: &mut HashMap<u32, u64, A, S>, a: u32, b: u32,
    /// ) -> Result<(), DuplicateHit> {
    ///     if let [Some(x), Some(y)] = map.try_get_disjoint_mut([&a, &b])? {
    ///         swap(x, y);
    ///     }
    ///     Ok(())
    /// }
    /// ```
    ///
    /// A structural change cannot invalidate a live result:
    ///
    /// ```compile_fail,E0499
    /// use allocx_hash::HashMap;
    /// use allocx_core::Release;
    /// use core::hash::BuildHasher;
    ///
    /// fn invalid<A: Release, S: BuildHasher>(map: &mut HashMap<u32, u64, A, S>) {
    ///     let [x] = map.try_get_disjoint_mut([&1]).expect("one key");
    ///     map.clear();
    ///     *x.expect("present") = 2;
    /// }
    /// ```
    pub fn try_get_disjoint_mut<Q: Hash + Eq + ?Sized, const N: usize>(
        &mut self,
        keys: [&Q; N],
    ) -> Result<[Option<&mut V>; N], DuplicateHit>
    where
        K: Borrow<Q>,
    {
        let slots = keys.map(|key| self.lookup(key).map(|hit| hit.slot));
        self.table.disjoint_values_mut(slots)
    }

    /// Removes and returns both fields without allocating.
    pub fn remove_entry<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
    {
        let hit = self.lookup(key)?;
        // SAFETY: No mutation has occurred since lookup under exclusive access.
        Some(unsafe { self.table.remove(hit) })
    }

    /// Removes a matching pair, dropping the stored key.
    pub fn remove<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        self.remove_entry(key).map(|(_, v)| v)
    }

    /// Guarantees additional fresh insertions or leaves the entire table unchanged.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError>
    where
        K: Hash,
    {
        self.table.reserve(additional, &self.builder)
    }

    /// Rebuilds at the smallest supported geometry, releasing empty storage.
    pub fn try_shrink_to_fit(&mut self) -> Result<(), ReserveError>
    where
        K: Hash,
    {
        self.table.shrink(&self.builder)
    }

    /// Copies into the supplied domain. Rehashes with the cloned builder.
    pub fn try_clone_in<D: Release>(
        &self,
        allocator: D,
    ) -> Result<HashMap<K, V, D, S, B>, ReserveError>
    where
        K: Clone + Hash,
        V: Clone,
        S: Clone,
    {
        let mut target = HashMap::<K, V, D, S, B>::try_with_capacity_and_hasher_in(
            self.len(),
            self.builder.clone(),
            allocator,
        )
        .map_err(|e| e.error())?;
        for (key, value) in self {
            let pair = (key.clone(), value.clone());
            let hash = target.builder.hash_one(&pair.0);
            target.table.append_clone(hash, pair);
        }
        Ok(target)
    }

    /// Copies into a clone of the current allocator handle.
    pub fn try_clone(&self) -> Result<Self, ReserveError>
    where
        K: Clone + Hash,
        V: Clone,
        S: Clone,
        A: Clone,
    {
        self.try_clone_in(self.allocator().clone())
    }
}

impl<K: Hash + Eq, V, A: Release, S: BuildHasher, B: Backend<K>> HashMap<K, V, A, S, B> {
    /// Replaces only a matching value. Failure returns the new key and value.
    pub fn try_insert(
        &mut self,
        key: K,
        value: V,
    ) -> Result<InsertOutcome<K, V>, MapInsertError<K, V>> {
        let hash = self.builder.hash_one(&key);
        match self.table.find(hash, |k| *k == key) {
            Search::Occupied(hit) => {
                let old_value = replace(self.table.pair_mut(hit.slot).1, value);
                Ok(InsertOutcome::Replaced {
                    unused_key: key,
                    old_value,
                })
            }
            Search::Vacant(token) => {
                // SAFETY: Fresh vacancy under the same exclusive borrow.
                unsafe { self.table.insert(hash, token, (key, value), &self.builder) }
                    .map_err(MapInsertError::from_pair)?;
                Ok(InsertOutcome::Inserted)
            }
        }
    }

    /// Gets the stored or vacant handle. Allocation is deferred to insertion.
    pub fn try_entry(&mut self, key: K) -> Result<Entry<'_, K, V, A, S, B>, TryEntryError<K>> {
        Entry::lookup(&mut self.table, &self.builder, key)
    }

    /// Commits a prefix, returning the rejected pair and leaving input at its tail.
    pub fn try_extend<I: Iterator<Item = (K, V)>>(
        &mut self,
        input: &mut I,
    ) -> Result<(), PushError<(K, V)>> {
        for (k, v) in input {
            self.try_insert(k, v).map_err(|e| e.failure)?;
        }
        Ok(())
    }

    /// Builds in an explicit domain with recoverable prefix, failed pair and tail.
    pub fn try_from_iter_with_hasher_in<I: IntoIterator<Item = (K, V)>>(
        input: I,
        builder: S,
        allocator: A,
    ) -> BuildResult<Self, K, V, I::IntoIter> {
        let mut map = Self::with_hasher_in(builder, allocator);
        let mut remaining = input.into_iter();
        if let Err(e) = map.try_extend(&mut remaining) {
            return Err(CollectError::new(e.error(), map, e.into_value(), remaining));
        }
        Ok(map)
    }

    /// Uses one default instance of the caller-selected builder type.
    /// Use [`Self::try_from_iter_with_hasher_in`] for explicit seeds or state.
    pub fn try_from_iter_in<I: IntoIterator<Item = (K, V)>>(
        input: I,
        allocator: A,
    ) -> BuildResult<Self, K, V, I::IntoIter>
    where
        S: Default,
    {
        <Self as TryFromIterIn>::try_from_iter_in(input, allocator)
    }

    /// Like `try_insert`, but panics on resource failure.
    #[cfg(feature = "panic-api")]
    pub fn insert(&mut self, key: K, value: V) -> InsertOutcome<K, V> {
        self.try_insert(key, value)
            .unwrap_or_else(|_| panic!("hash insertion failed"))
    }
}

impl<K, V, A: Release, S, B: Backend<K>> AllocatorAware for HashMap<K, V, A, S, B> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<K: Hash, V, A: Release, S: BuildHasher, B: Backend<K>> TryReserve for HashMap<K, V, A, S, B> {
    fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve(additional)
    }
}

impl<K: Clone + Hash, V: Clone, A: Release, S: BuildHasher + Clone, B: Backend<K>> TryCloneIn
    for HashMap<K, V, A, S, B>
{
    type Cloned<D: Release> = HashMap<K, V, D, S, B>;

    fn try_clone_in<D: Release>(&self, allocator: D) -> Result<Self::Cloned<D>, ReserveError> {
        self.try_clone_in(allocator)
    }
}

impl<K: Clone + Hash, V: Clone, A: Release + Clone, S: BuildHasher + Clone, B: Backend<K>> TryClone
    for HashMap<K, V, A, S, B>
{
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, ReserveError> {
        self.try_clone()
    }
}

impl<K: Hash + Eq, V, A: Release, S: BuildHasher + Default, B: Backend<K>> TryFromIterIn
    for HashMap<K, V, A, S, B>
{
    type Item = (K, V);
    type Error<I: Iterator<Item = Self::Item>> = MapTryFromIterError<I, K, V, A, S, B>;

    fn try_from_iter_in<I: IntoIterator<Item = Self::Item>>(
        input: I,
        allocator: A,
    ) -> Result<Self, Self::Error<I::IntoIter>> {
        Self::try_from_iter_with_hasher_in(input, S::default(), allocator)
    }
}

impl<K: Hash + Eq, V, A: Release, S: BuildHasher, B: Backend<K>> TryExtend<(K, V)>
    for HashMap<K, V, A, S, B>
{
    fn try_extend<I: Iterator<Item = (K, V)>>(
        &mut self,
        input: &mut I,
    ) -> Result<(), PushError<(K, V)>> {
        self.try_extend(input)
    }
}

impl<K, V, A: Release, S, B: Backend<K>> IntoIterator for HashMap<K, V, A, S, B> {
    type Item = (K, V);
    type IntoIter = IntoIter<K, V, A, B>;

    fn into_iter(self) -> Self::IntoIter {
        IntoIter::new(self.table)
    }
}

impl<'a, K, V, A: Release, S, B: Backend<K>> IntoIterator for &'a HashMap<K, V, A, S, B> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, K, V, A: Release, S, B: Backend<K>> IntoIterator for &'a mut HashMap<K, V, A, S, B> {
    type Item = (&'a K, &'a mut V);
    type IntoIter = IterMut<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<K, V, A: Release, S, F: FnMut(&K, &mut V) -> bool, B: Backend<K>> Iterator
    for ExtractIf<'_, K, V, A, S, F, B>
{
    type Item = (K, V);

    fn next(&mut self) -> Option<Self::Item> {
        self.map.extract_next(&mut self.cursor, &mut self.predicate)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.map.len()))
    }
}

impl<K, V, A: Release, S, F: FnMut(&K, &mut V) -> bool, B: Backend<K>> FusedIterator
    for ExtractIf<'_, K, V, A, S, F, B>
{
}

impl<K: fmt::Debug, V: fmt::Debug, A: Release, S, B: Backend<K>> fmt::Debug
    for HashMap<K, V, A, S, B>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self).finish()
    }
}

impl<
    K: Hash + Eq,
    V: PartialEq,
    A: Release,
    S: BuildHasher,
    B: Backend<K>,
    D: Release,
    T: BuildHasher,
    C: Backend<K>,
> PartialEq<HashMap<K, V, D, T, C>> for HashMap<K, V, A, S, B>
{
    fn eq(&self, other: &HashMap<K, V, D, T, C>) -> bool {
        self.len() == other.len() && self.iter().all(|(k, v)| other.get(k) == Some(v))
    }
}

impl<K: Hash + Eq, V: Eq, A: Release, S: BuildHasher, B: Backend<K>> Eq for HashMap<K, V, A, S, B> {}

#[cfg(feature = "panic-api")]
impl<K: Borrow<Q>, V, A: Release, S: BuildHasher, B: Backend<K>, Q: Hash + Eq + ?Sized> Index<&Q>
    for HashMap<K, V, A, S, B>
{
    type Output = V;

    fn index(&self, key: &Q) -> &V {
        self.get(key).expect("key not in hash map")
    }
}

#[cfg(feature = "panic-api")]
impl<K: Hash + Eq, V, A: Release, S: BuildHasher, B: Backend<K>> Extend<(K, V)>
    for HashMap<K, V, A, S, B>
{
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, input: I) {
        self.try_extend(&mut input.into_iter())
            .unwrap_or_else(|_| panic!("hash extension failed"));
    }
}

#[cfg(feature = "panic-api")]
impl<K: Hash + Eq, V, A: Release + Default, S: BuildHasher + Default, B: Backend<K>>
    FromIterator<(K, V)> for HashMap<K, V, A, S, B>
{
    fn from_iter<I: IntoIterator<Item = (K, V)>>(input: I) -> Self {
        <Self as TryFromIterIn>::try_from_iter(input)
            .unwrap_or_else(|_| panic!("allocx: HashMap::from_iter failed"))
    }
}
