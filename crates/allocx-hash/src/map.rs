#[cfg(feature = "serde")]
use serde::{Serialize, Serializer, ser::SerializeMap};

use core::{
    borrow::Borrow,
    fmt,
    hash::{BuildHasher, Hash},
    iter::FusedIterator,
    mem::replace,
};

use allocx_core::{
    AllocatorAware, BudgetPort, BuildError, CollectError, NewIn, PushError, Rebuild, Release,
    ReserveError, TryClone, TryCloneIn, TryExtend, TryFromIterIn, TryReserve, Unmetered,
};

use crate::{
    backend::{Backend, BatchSlot, Cursor, DuplicateHit, Hit, RebuildError, Search, Swiss},
    entry::{Entry, TryEntryError},
    iter::{IntoIter, Iter, IterMut, Keys, Values, ValuesMut},
    storage::Table,
};

#[cfg(feature = "inspect-ext")]
use crate::LookupSamples;
#[cfg(feature = "inspect-ext")]
use allocx_core::{Inspect, InspectNodeIndex, InspectOutput};

#[cfg(feature = "diagnostics")]
use crate::backend::{Diagnostics, Probe};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicCause, PanicReport, Role, Site};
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
pub struct HashMap<K, V, A: Release, S, B: Backend<K> = Swiss, P: BudgetPort<Rebuild> = Unmetered> {
    table: Table<K, V, A, B, P>,
    builder: S,
}

/// A recoverable constructor failure with its prefix, rejected pair and tail.
pub type MapTryFromIterError<I, K, V, A, S, B = Swiss, P = Unmetered> =
    CollectError<HashMap<K, V, A, S, B, P>, (K, V), I>;
type EntryResult<'a, K, V, A, S, B, P> = Result<Entry<'a, K, V, A, S, B, P>, TryEntryError<K>>;

/// A lazy filter. Dropping it leaves all unvisited entries in place.
pub struct ExtractIf<
    'a,
    K,
    V,
    A: Release,
    S,
    F,
    B: Backend<K> = Swiss,
    P: BudgetPort<Rebuild> = Unmetered,
> {
    map: &'a mut HashMap<K, V, A, S, B, P>,
    cursor: Cursor,
    predicate: F,
}

#[cfg(feature = "panic-api")]
impl<K, V> DescribePanic for MapInsertError<K, V> {
    fn panic_cause(&self) -> PanicCause {
        PanicCause::reserve(self.error())
    }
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
        Self::with_budget_in(builder, allocator, Unmetered)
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
        Self::try_with_capacity_and_budget_in(n, builder, allocator, Unmetered).map_err(|error| {
            let parts = error.into_parts();
            BuildError::new(parts.error, parts.value, parts.allocator.0)
        })
    }

    /// Constructs an empty collection with the specified capacity, builder and allocator.
    ///
    /// # Panics
    /// Panics if the requested capacity cannot be reserved.
    /// For a recoverable error use [`Self::try_with_capacity_and_hasher_in`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn with_capacity_and_hasher_in(n: usize, builder: S, allocator: A) -> Self
    where
        S: BuildHasher,
    {
        PanicReport::or_raise(
            Self::try_with_capacity_and_hasher_in(n, builder, allocator),
            const { Site::new("HashMap::with_capacity_and_hasher_in") },
        )
    }
}

impl<K, V, A: Release, S: BuildHasher, B: Backend<K>> HashMap<K, V, A, S, B> {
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
        self.try_clone_with_budget_in(allocator, Unmetered)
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

impl<K, V, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>> HashMap<K, V, A, S, B, P> {
    #[cfg(feature = "inspect-ext")]
    pub(crate) fn inspect_set(
        &self,
        out: &mut InspectOutput<'_>,
        parent: Option<InspectNodeIndex>,
    ) {
        self.table
            .inspect_table(out, parent, "allocx-hash::HashSet");
    }

    /// Binds a rebuild port. No budget is used until a block is requested.
    ///
    /// Every replacement reserves transient bytes for the new block and
    /// migration scratch before either allocation. Initial construction
    /// charges only control bytes. See the [crate overview](crate).
    pub fn with_budget_in(builder: S, allocator: A, budget: P) -> Self
    where
        S: BuildHasher,
    {
        Self {
            table: Table::empty(allocator, budget),
            builder,
        }
    }

    /// Preallocates with a rebuild budget. Failure returns the builder and (allocator, port).
    pub fn try_with_capacity_and_budget_in(
        n: usize,
        builder: S,
        allocator: A,
        budget: P,
    ) -> Result<Self, BuildError<S, (A, P)>>
    where
        S: BuildHasher,
    {
        match Table::with_capacity(n, allocator, budget) {
            Ok(table) => Ok(Self { table, builder }),
            Err(error) => {
                let (reason, resources) = error.into_parts();
                Err(BuildError::new(reason, builder, resources))
            }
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
    ) -> ExtractIf<'_, K, V, A, S, F, B, P> {
        ExtractIf {
            map: self,
            cursor: Cursor::default(),
            predicate,
        }
    }

    /// Keeps only matching entries without allocating.
    pub fn retain(&mut self, mut predicate: impl FnMut(&K, &mut V) -> bool) {
        if B::SLACK == 0 {
            self.table.retain_swiss(predicate);
        } else {
            self.extract_if(|k, v| !predicate(k, v)).for_each(drop);
        }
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

impl<K, V, A: Release, S: BuildHasher, B: Backend<K>, P: BudgetPort<Rebuild>>
    HashMap<K, V, A, S, B, P>
{
    fn lookup<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<Hit>
    where
        K: Borrow<Q>,
    {
        let hash = self.builder.hash_one(key);
        self.table.lookup(hash, |k| k.borrow() == key)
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
        let hit = self.lookup(key)?;
        // SAFETY: lookup has just compared the key in this initialized slot,
        // and the same shared table borrow keeps both fields live and stable.
        Some(unsafe { self.table.view().live_pair(hit.slot) })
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
        let slots = keys.map(|key| BatchSlot::new(self.lookup(key)));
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
        self.table.reserve(additional, &self.builder, |e| {
            ReserveError::Alloc(e.alloc_error())
        })
    }

    /// Ensures space for at least this many additional entries.
    ///
    /// # Panics
    /// Panics if the requested capacity cannot be reserved.
    /// For a recoverable error use [`Self::try_reserve`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn reserve(&mut self, additional: usize)
    where
        K: Hash,
    {
        PanicReport::or_raise(
            self.try_reserve(additional),
            const { Site::new("HashMap::reserve") },
        )
    }

    /// Rebuilds at the smallest supported geometry, releasing empty storage.
    pub fn try_shrink_to_fit(&mut self) -> Result<(), ReserveError>
    where
        K: Hash,
    {
        self.table
            .shrink(&self.builder, |e| ReserveError::Alloc(e.alloc_error()))
    }

    /// Rebuilds at the smallest supported geometry for the current entries.
    ///
    /// # Panics
    /// Panics if the rebuild cannot be completed.
    /// For a recoverable error use [`Self::try_shrink_to_fit`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn shrink_to_fit(&mut self)
    where
        K: Hash,
    {
        PanicReport::or_raise(
            self.try_shrink_to_fit(),
            const { Site::new("HashMap::shrink_to_fit") },
        )
    }

    /// Like [`Self::try_reserve`], preserving a rebuild-port refusal verbatim.
    pub fn try_reserve_detailed(&mut self, additional: usize) -> Result<(), RebuildError>
    where
        K: Hash,
    {
        self.table
            .reserve(additional, &self.builder, RebuildError::Budget)
    }

    /// Like [`Self::try_shrink_to_fit`], preserving a rebuild-port refusal verbatim.
    pub fn try_shrink_to_fit_detailed(&mut self) -> Result<(), RebuildError>
    where
        K: Hash,
    {
        self.table.shrink(&self.builder, RebuildError::Budget)
    }

    /// Clones into an explicitly bound destination without copying the source charge.
    pub fn try_clone_with_budget_in<D: Release, R: BudgetPort<Rebuild>>(
        &self,
        allocator: D,
        budget: R,
    ) -> Result<HashMap<K, V, D, S, B, R>, ReserveError>
    where
        K: Clone + Hash,
        V: Clone,
        S: Clone,
    {
        let mut target = HashMap::<K, V, D, S, B, R>::try_with_capacity_and_budget_in(
            self.len(),
            self.builder.clone(),
            allocator,
            budget,
        )
        .map_err(|e| e.error())?;
        let mut hint = 0;
        for (key, value) in self {
            let pair = (key.clone(), value.clone());
            let hash = target.builder.hash_one(&pair.0);
            hint = target.table.append_clone(hash, pair, hint);
        }
        Ok(target)
    }
}

impl<K: Hash + Eq, V, A: Release, S: BuildHasher, B: Backend<K>, P: BudgetPort<Rebuild>>
    HashMap<K, V, A, S, B, P>
{
    /// Replaces only a matching value. Failure returns the new key and value.
    pub fn try_insert(
        &mut self,
        key: K,
        value: V,
    ) -> Result<InsertOutcome<K, V>, MapInsertError<K, V>> {
        self.insert_one::<false>(key, value)
    }

    // Only collection into a brand new table can skip tombstone discovery.
    #[inline]
    fn insert_one<const BUILD: bool>(
        &mut self,
        key: K,
        value: V,
    ) -> Result<InsertOutcome<K, V>, MapInsertError<K, V>> {
        let hash = self.builder.hash_one(&key);
        let search = if BUILD {
            self.table.find_build(hash, |k| *k == key)
        } else {
            self.table.find(hash, |k| *k == key)
        };
        match search {
            Search::Occupied(hit) => {
                let old_value = replace(self.table.pair_mut(hit.slot).1, value);
                Ok(InsertOutcome::Replaced {
                    unused_key: key,
                    old_value,
                })
            }
            Search::Vacant(token) => {
                // SAFETY: Fresh vacancy under the same exclusive borrow.
                unsafe {
                    if BUILD {
                        self.table
                            .insert_build(hash, token, (key, value), &self.builder)
                    } else {
                        self.table.insert(hash, token, (key, value), &self.builder)
                    }
                }
                .map_err(MapInsertError::from_pair)?;
                Ok(InsertOutcome::Inserted)
            }
        }
    }

    #[inline]
    pub(crate) fn collect_pair(&mut self, key: K, value: V) -> Result<(), PushError<(K, V)>> {
        self.insert_one::<true>(key, value).map_err(|e| e.failure)?;
        Ok(())
    }

    /// Gets the stored or vacant handle. Allocation is deferred to insertion.
    pub fn try_entry(&mut self, key: K) -> EntryResult<'_, K, V, A, S, B, P> {
        Entry::lookup(&mut self.table, &self.builder, key)
    }

    /// Borrows the occupied or vacant position for a key.
    ///
    /// # Panics
    /// Panics if a vacancy cannot be represented.
    /// For a recoverable error use [`Self::try_entry`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn entry(&mut self, key: K) -> Entry<'_, K, V, A, S, B, P> {
        PanicReport::or_raise(self.try_entry(key), const { Site::new("HashMap::entry") })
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

    /// Like `try_insert`, but panics on resource failure.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn insert(&mut self, key: K, value: V) -> InsertOutcome<K, V> {
        PanicReport::or_raise(
            self.try_insert(key, value),
            const { Site::new("HashMap::insert") },
        )
    }
}

impl<K, V, A: Release, S: BuildHasher + Default, B: Backend<K>> NewIn for HashMap<K, V, A, S, B> {
    fn new_in(allocator: A) -> Self {
        Self::with_hasher_in(S::default(), allocator)
    }
}

impl<K, V, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>> AllocatorAware
    for HashMap<K, V, A, S, B, P>
{
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<K: Hash, V, A: Release, S: BuildHasher, B: Backend<K>, P: BudgetPort<Rebuild>> TryReserve
    for HashMap<K, V, A, S, B, P>
{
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
        let mut map = Self::new_in(allocator);
        let mut remaining = input.into_iter();
        for (key, value) in remaining.by_ref() {
            if let Err(e) = map.collect_pair(key, value) {
                return Err(CollectError::new(e.error(), map, e.into_value(), remaining));
            }
        }
        Ok(map)
    }
}

impl<K: Hash + Eq, V, A: Release, S: BuildHasher, B: Backend<K>, P: BudgetPort<Rebuild>>
    TryExtend<(K, V)> for HashMap<K, V, A, S, B, P>
{
    fn try_extend<I: Iterator<Item = (K, V)>>(
        &mut self,
        input: &mut I,
    ) -> Result<(), PushError<(K, V)>> {
        self.try_extend(input)
    }
}

impl<K, V, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>> IntoIterator
    for HashMap<K, V, A, S, B, P>
{
    type Item = (K, V);
    type IntoIter = IntoIter<K, V, A, B, P>;

    fn into_iter(self) -> Self::IntoIter {
        IntoIter::new(self.table)
    }
}

impl<'a, K, V, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>> IntoIterator
    for &'a HashMap<K, V, A, S, B, P>
{
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, K, V, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>> IntoIterator
    for &'a mut HashMap<K, V, A, S, B, P>
{
    type Item = (&'a K, &'a mut V);
    type IntoIter = IterMut<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<K, V, A: Release, S, F: FnMut(&K, &mut V) -> bool, B: Backend<K>, P: BudgetPort<Rebuild>>
    Iterator for ExtractIf<'_, K, V, A, S, F, B, P>
{
    type Item = (K, V);

    fn next(&mut self) -> Option<Self::Item> {
        self.map.extract_next(&mut self.cursor, &mut self.predicate)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.map.len()))
    }
}

impl<K, V, A: Release, S, F: FnMut(&K, &mut V) -> bool, B: Backend<K>, P: BudgetPort<Rebuild>>
    FusedIterator for ExtractIf<'_, K, V, A, S, F, B, P>
{
}

impl<K: fmt::Debug, V: fmt::Debug, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>> fmt::Debug
    for HashMap<K, V, A, S, B, P>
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
    P: BudgetPort<Rebuild>,
    D: Release,
    T: BuildHasher,
    C: Backend<K>,
    R: BudgetPort<Rebuild>,
> PartialEq<HashMap<K, V, D, T, C, R>> for HashMap<K, V, A, S, B, P>
{
    fn eq(&self, other: &HashMap<K, V, D, T, C, R>) -> bool {
        self.len() == other.len() && self.iter().all(|(k, v)| other.get(k) == Some(v))
    }
}

impl<K: Hash + Eq, V: Eq, A: Release, S: BuildHasher, B: Backend<K>, P: BudgetPort<Rebuild>> Eq
    for HashMap<K, V, A, S, B, P>
{
}

#[cfg(feature = "panic-api")]
impl<
    K: Borrow<Q>,
    V,
    A: Release,
    S: BuildHasher,
    B: Backend<K>,
    P: BudgetPort<Rebuild>,
    Q: Hash + Eq + ?Sized,
> Index<&Q> for HashMap<K, V, A, S, B, P>
{
    type Output = V;

    #[track_caller]
    fn index(&self, key: &Q) -> &V {
        match self.get(key) {
            Some(value) => value,
            None => PanicReport::raise(PanicReport::new(
                const { Site::new("HashMap::index") },
                PanicCause::missing(Role::Key),
            )),
        }
    }
}

#[cfg(feature = "panic-api")]
impl<K: Hash + Eq, V, A: Release, S: BuildHasher, B: Backend<K>, P: BudgetPort<Rebuild>>
    Extend<(K, V)> for HashMap<K, V, A, S, B, P>
{
    #[track_caller]
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, input: I) {
        let mut iter = input.into_iter();
        if let Err(error) = self.try_extend(&mut iter) {
            let report =
                PanicReport::new(const { Site::new("HashMap::extend") }, error.panic_cause());
            drop(error);
            drop(iter);
            report.raise();
        }
    }
}

#[cfg(feature = "panic-api")]
impl<K: Hash + Eq, V, A: Release + Default, S: BuildHasher + Default, B: Backend<K>>
    FromIterator<(K, V)> for HashMap<K, V, A, S, B>
{
    #[track_caller]
    fn from_iter<I: IntoIterator<Item = (K, V)>>(input: I) -> Self {
        PanicReport::or_raise(
            <Self as TryFromIterIn>::try_from_iter(input),
            const { Site::new("HashMap::from_iter") },
        )
    }
}

#[cfg(feature = "inspect-ext")]
impl<K, V, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>> Inspect
    for HashMap<K, V, A, S, B, P>
{
    fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        self.table
            .inspect_table(out, parent, "allocx-hash::HashMap");
    }
}

#[cfg(feature = "inspect-ext")]
impl<K, V, A: Release, S: BuildHasher, B: Backend<K>, P: BudgetPort<Rebuild>>
    HashMap<K, V, A, S, B, P>
{
    /// One ordinary lookup with explicit, caller-owned observations. Neither
    /// hash nor equality is replayed, including on a sampling boundary.
    pub fn get_observed<Q: Hash + Eq + ?Sized>(
        &self,
        key: &Q,
        samples: &mut LookupSamples<B, false>,
    ) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.observed_pair(key, samples).map(|(_, v)| v)
    }

    pub(crate) fn observed_pair<Q: Hash + Eq + ?Sized, const SET: bool>(
        &self,
        key: &Q,
        samples: &mut LookupSamples<B, SET>,
    ) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
    {
        self.table
            .observed(self.builder.hash_one(key), |k| k.borrow() == key, samples)
    }
}

#[cfg(feature = "serde")]
impl<K, V, A, S, B, P> Serialize for HashMap<K, V, A, S, B, P>
where
    A: Release,
    B: Backend<K>,
    P: BudgetPort<Rebuild>,
    K: Serialize,
    V: Serialize,
{
    fn serialize<Out: Serializer>(&self, serializer: Out) -> Result<Out::Ok, Out::Error> {
        let mut output = serializer.serialize_map(Some(self.len()))?;
        for (key, value) in self.iter() {
            output.serialize_entry(key, value)?;
        }
        output.end()
    }
}
