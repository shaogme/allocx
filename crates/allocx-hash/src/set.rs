#[cfg(feature = "serde")]
use serde::{Serialize, Serializer, ser::SerializeSeq};

use core::{
    borrow::Borrow,
    fmt,
    hash::{BuildHasher, Hash},
    iter::FusedIterator,
};

use allocx_core::{
    AllocatorAware, BudgetPort, BuildError, CollectError, NewIn, PushError, Rebuild, Release,
    ReserveError, TryClone, TryCloneIn, TryExtend, TryFromIterIn, TryReserve, Unmetered,
};

use crate::{
    backend::{Backend, Cursor, RebuildError, Swiss},
    iter::{IntoIter, Keys},
    map::{HashMap, InsertOutcome},
};

#[cfg(feature = "inspect-ext")]
use crate::LookupSamples;
#[cfg(feature = "inspect-ext")]
use allocx_core::{Inspect, InspectNodeIndex, InspectOutput};

#[cfg(feature = "diagnostics")]
use crate::backend::{Diagnostics, Probe};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicReport, Site};

/// A set built on the map's zero-sized value path.
pub struct HashSet<K, A: Release, S, B: Backend<K> = Swiss, P: BudgetPort<Rebuild> = Unmetered> {
    map: HashMap<K, (), A, S, B, P>,
}

/// Result of a successful set insertion.
#[derive(Debug, Eq, PartialEq)]
pub enum SetInsertOutcome<K> {
    /// The set now owns the input.
    Inserted,
    /// An equivalent key was already present. Returns the unconsumed input.
    AlreadyPresent(K),
}

/// A lazy consuming filter. Dropping it leaves unvisited entries alone.
pub struct SetExtractIf<
    'a,
    K,
    A: Release,
    S,
    F,
    B: Backend<K> = Swiss,
    P: BudgetPort<Rebuild> = Unmetered,
> {
    map: &'a mut HashMap<K, (), A, S, B, P>,
    cursor: Cursor,
    predicate: F,
}

/// An owning set iterator, which releases unvisited keys on drop.
pub struct SetIntoIter<K, A: Release, B: Backend<K> = Swiss, P: BudgetPort<Rebuild> = Unmetered>(
    IntoIter<K, (), A, B, P>,
);

// The ordinary iterator fixes which stored references are returned. A
// cardinality-only consumer can instead probe from either side.
struct SetOperation<I, F> {
    items: I,
    count_all: Option<F>,
}

impl<I: Iterator, F: FnOnce() -> usize> Iterator for SetOperation<I, F> {
    type Item = I::Item;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        // Invalidate before a potentially panicking Hash or Eq callback.
        self.count_all = None;
        self.items.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.items.size_hint()
    }

    #[inline]
    fn count(self) -> usize {
        match self.count_all {
            Some(count) => count(),
            None => self.items.count(),
        }
    }

    #[inline]
    fn fold<T, G: FnMut(T, Self::Item) -> T>(self, init: T, f: G) -> T {
        self.items.fold(init, f)
    }
}

/// An insertion failure returning the rejected input.
pub type SetInsertError<K> = PushError<K>;
/// A shared iterator over live keys in unspecified order.
pub type SetIter<'a, K> = Keys<'a, K, ()>;
/// The partial set, rejected item and remaining iterator on construction failure.
pub type SetTryFromIterError<I, K, A, S, B = Swiss, P = Unmetered> =
    CollectError<HashSet<K, A, S, B, P>, K, I>;

impl<K, A: Release, S, B: Backend<K>> HashSet<K, A, S, B> {
    /// Creates an empty set without allocating.
    pub fn with_hasher_in(builder: S, allocator: A) -> Self
    where
        S: BuildHasher,
    {
        Self {
            map: HashMap::with_hasher_in(builder, allocator),
        }
    }

    /// Reserves for n distinct entries or recovers both original handles.
    pub fn try_with_capacity_and_hasher_in(
        n: usize,
        builder: S,
        allocator: A,
    ) -> Result<Self, BuildError<S, A>>
    where
        S: BuildHasher,
    {
        HashMap::try_with_capacity_and_hasher_in(n, builder, allocator).map(|map| Self { map })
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
            const { Site::new("HashSet::with_capacity_and_hasher_in") },
        )
    }
}

impl<K, A: Release, S: BuildHasher, B: Backend<K>> HashSet<K, A, S, B> {
    /// Copies into the requested domain with a cloned builder.
    pub fn try_clone_in<D: Release>(
        &self,
        allocator: D,
    ) -> Result<HashSet<K, D, S, B>, ReserveError>
    where
        K: Hash + Clone,
        S: Clone,
    {
        self.map.try_clone_in(allocator).map(|map| HashSet { map })
    }

    /// Copies into a clone of the current allocator handle.
    pub fn try_clone(&self) -> Result<Self, ReserveError>
    where
        K: Hash + Clone,
        S: Clone,
        A: Clone,
    {
        self.try_clone_in(self.allocator().clone())
    }
}

impl<K, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>> HashSet<K, A, S, B, P> {
    /// Binds a rebuild port without allocating or consuming its allowance.
    pub fn with_budget_in(builder: S, allocator: A, budget: P) -> Self
    where
        S: BuildHasher,
    {
        Self {
            map: HashMap::with_budget_in(builder, allocator, budget),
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
        HashMap::try_with_capacity_and_budget_in(n, builder, allocator, budget)
            .map(|map| Self { map })
    }

    /// Borrows the actual allocator handle.
    pub fn allocator(&self) -> &A {
        self.map.allocator()
    }

    /// Borrows the set's hash builder.
    pub fn hasher(&self) -> &S {
        self.map.hasher()
    }

    /// Number of distinct keys.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether the set is empty.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Guaranteed total size for consecutive insertions without table allocation.
    pub fn capacity(&self) -> usize {
        self.map.capacity()
    }

    /// Drops all keys, retaining the allocation on normal return.
    pub fn clear(&mut self) {
        self.map.clear();
    }

    /// Borrows the stored keys.
    pub fn iter(&self) -> SetIter<'_, K> {
        self.map.keys()
    }

    /// Lazily removes entries matching the given predicate.
    pub fn extract_if<F: FnMut(&K) -> bool>(
        &mut self,
        predicate: F,
    ) -> SetExtractIf<'_, K, A, S, F, B, P> {
        SetExtractIf {
            map: &mut self.map,
            cursor: Cursor::default(),
            predicate,
        }
    }

    /// Keeps only matching entries without allocating.
    pub fn retain(&mut self, mut predicate: impl FnMut(&K) -> bool) {
        self.map.retain(|k, _| predicate(k));
    }

    /// Replays one lookup without changing the table, recording logical work.
    #[cfg(feature = "diagnostics")]
    pub fn probe<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Probe
    where
        K: Borrow<Q>,
        S: BuildHasher,
    {
        self.map.probe(key)
    }

    /// Returns a structural snapshot, possibly traversing all chains.
    #[cfg(feature = "diagnostics")]
    pub fn diagnostics(&self) -> Diagnostics {
        self.map.diagnostics()
    }
}

impl<K, A: Release, S: BuildHasher, B: Backend<K>, P: BudgetPort<Rebuild>> HashSet<K, A, S, B, P> {
    /// Borrows the original key matching a borrowed view.
    pub fn get<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&K>
    where
        K: Borrow<Q>,
    {
        self.map.get_key_value(key).map(|(k, _)| k)
    }

    /// Borrows the original stored keys in request order, including repeats.
    ///
    /// Misses yield `None`. No table allocation; O(N) stack. An empty batch
    /// hashes nothing.
    pub fn get_many<Q: Hash + Eq + ?Sized, const N: usize>(&self, keys: [&Q; N]) -> [Option<&K>; N]
    where
        K: Borrow<Q>,
    {
        keys.map(|key| self.get(key))
    }

    /// Tests for a matching key.
    pub fn contains<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.map.contains_key(key)
    }

    /// Tests membership in request order, including repeats, without allocating.
    /// Uses O(N) stack. An empty batch hashes nothing.
    pub fn contains_many<Q: Hash + Eq + ?Sized, const N: usize>(&self, keys: [&Q; N]) -> [bool; N]
    where
        K: Borrow<Q>,
    {
        keys.map(|key| self.contains(key))
    }

    /// Removes the stored key and returns it, if present.
    pub fn take<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<K>
    where
        K: Borrow<Q>,
    {
        self.map.remove_entry(key).map(|(k, _)| k)
    }

    /// Removes and drops a matching key.
    pub fn remove<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.take(key).is_some()
    }

    /// Reserves enough space for additional fresh keys.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError>
    where
        K: Hash,
    {
        self.map.try_reserve(additional)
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
            const { Site::new("HashSet::reserve") },
        )
    }

    /// Rebuilds in the smallest supported geometry, releasing empty storage.
    pub fn try_shrink_to_fit(&mut self) -> Result<(), ReserveError>
    where
        K: Hash,
    {
        self.map.try_shrink_to_fit()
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
            const { Site::new("HashSet::shrink_to_fit") },
        )
    }

    /// Like [`Self::try_reserve`], preserving a rebuild-port refusal verbatim.
    pub fn try_reserve_detailed(&mut self, additional: usize) -> Result<(), RebuildError>
    where
        K: Hash,
    {
        self.map.try_reserve_detailed(additional)
    }

    /// Like [`Self::try_shrink_to_fit`], preserving a rebuild-port refusal verbatim.
    pub fn try_shrink_to_fit_detailed(&mut self) -> Result<(), RebuildError>
    where
        K: Hash,
    {
        self.map.try_shrink_to_fit_detailed()
    }

    /// Clones into an explicitly bound destination without copying the source charge.
    pub fn try_clone_with_budget_in<D: Release, R: BudgetPort<Rebuild>>(
        &self,
        allocator: D,
        budget: R,
    ) -> Result<HashSet<K, D, S, B, R>, ReserveError>
    where
        K: Hash + Clone,
        S: Clone,
    {
        self.map
            .try_clone_with_budget_in(allocator, budget)
            .map(|map| HashSet { map })
    }
}

impl<K: Hash + Eq, A: Release, S: BuildHasher, B: Backend<K>, P: BudgetPort<Rebuild>>
    HashSet<K, A, S, B, P>
{
    /// Returns an equivalent input key untouched, or adopts a fresh one.
    pub fn try_insert(&mut self, key: K) -> Result<SetInsertOutcome<K>, SetInsertError<K>> {
        match self.map.try_insert(key, ()) {
            Ok(InsertOutcome::Inserted) => Ok(SetInsertOutcome::Inserted),
            Ok(InsertOutcome::Replaced { unused_key, .. }) => {
                Ok(SetInsertOutcome::AlreadyPresent(unused_key))
            }
            Err(e) => Err(PushError::new(e.error(), e.into_inputs().0)),
        }
    }

    /// Commits a prefix; the caller keeps the remaining iterator.
    pub fn try_extend<I: Iterator<Item = K>>(&mut self, input: &mut I) -> Result<(), PushError<K>> {
        for key in input {
            self.try_insert(key)?;
        }
        Ok(())
    }

    /// Iterates the stored left keys present in both sets.
    pub fn intersection<'a, D: Release, T: BuildHasher, C: Backend<K>>(
        &'a self,
        other: &'a HashSet<K, D, T, C, impl BudgetPort<Rebuild>>,
    ) -> impl Iterator<Item = &'a K> + 'a {
        self.iter().filter(move |&k| other.contains(k))
    }

    /// Iterates left keys not present in the right set.
    pub fn difference<'a, D: Release, T: BuildHasher, C: Backend<K>>(
        &'a self,
        other: &'a HashSet<K, D, T, C, impl BudgetPort<Rebuild>>,
    ) -> impl Iterator<Item = &'a K> + 'a {
        self.iter().filter(move |&k| !other.contains(k))
    }

    /// Iterates the union, preferring left keys.
    ///
    /// Counting may probe either set without visiting every element of the union.
    #[inline]
    pub fn union<'a, D: Release, T: BuildHasher, C: Backend<K>>(
        &'a self,
        other: &'a HashSet<K, D, T, C, impl BudgetPort<Rebuild>>,
    ) -> impl Iterator<Item = &'a K> + 'a {
        SetOperation {
            items: self.iter().chain(other.difference(self)),
            count_all: Some(move || {
                // Prefer fewer lookups unless this risks scanning a larger table.
                if self.is_empty() {
                    other.len()
                } else if self.len() < other.len() && self.capacity() <= other.capacity() {
                    other.len() + self.difference(other).count()
                } else {
                    self.len() + other.difference(self).count()
                }
            }),
        }
    }

    /// Iterates keys in exactly one set, yielding left-only keys before right-only keys.
    ///
    /// Counting a fresh iterator may probe either set instead of visiting both.
    #[inline]
    pub fn symmetric_difference<'a, D: Release, T: BuildHasher, C: Backend<K>>(
        &'a self,
        other: &'a HashSet<K, D, T, C, impl BudgetPort<Rebuild>>,
    ) -> impl Iterator<Item = &'a K> + 'a {
        SetOperation {
            items: self.difference(other).chain(other.difference(self)),
            count_all: Some(move || {
                if self.is_empty() || other.is_empty() {
                    return self.len().max(other.len());
                }
                // Count each common key just once. Include the control-word
                // scan cost so a sparse, over-reserved set need not be scanned.
                let work = |len: usize, capacity: usize| len.saturating_add(capacity / 8);
                let common =
                    if work(self.len(), self.capacity()) <= work(other.len(), other.capacity()) {
                        self.intersection(other).count()
                    } else {
                        other.intersection(self).count()
                    };
                // Only the final result, not the sum of both input lengths,
                // needs to fit in usize.
                (self.len() - common) + (other.len() - common)
            }),
        }
    }

    /// Checks if all left keys are present in the right set.
    pub fn is_subset<D: Release, T: BuildHasher, C: Backend<K>>(
        &self,
        other: &HashSet<K, D, T, C, impl BudgetPort<Rebuild>>,
    ) -> bool {
        self.len() <= other.len() && self.iter().all(|k| other.contains(k))
    }

    /// Checks whether no key occurs in both sets.
    pub fn is_disjoint<D: Release, T: BuildHasher, C: Backend<K>>(
        &self,
        other: &HashSet<K, D, T, C, impl BudgetPort<Rebuild>>,
    ) -> bool {
        self.intersection(other).next().is_none()
    }

    /// Panics on resource failure.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn insert(&mut self, key: K) -> SetInsertOutcome<K> {
        PanicReport::or_raise(self.try_insert(key), const { Site::new("HashSet::insert") })
    }
}

impl<K, A: Release, S: BuildHasher + Default, B: Backend<K>> NewIn for HashSet<K, A, S, B> {
    fn new_in(allocator: A) -> Self {
        Self::with_hasher_in(S::default(), allocator)
    }
}

impl<K, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>> AllocatorAware
    for HashSet<K, A, S, B, P>
{
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<K: Hash, A: Release, S: BuildHasher, B: Backend<K>, P: BudgetPort<Rebuild>> TryReserve
    for HashSet<K, A, S, B, P>
{
    fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve(additional)
    }
}

impl<K: Clone + Hash, A: Release, S: BuildHasher + Clone, B: Backend<K>> TryCloneIn
    for HashSet<K, A, S, B>
{
    type Cloned<D: Release> = HashSet<K, D, S, B>;

    fn try_clone_in<D: Release>(&self, allocator: D) -> Result<Self::Cloned<D>, ReserveError> {
        self.try_clone_in(allocator)
    }
}

impl<K: Clone + Hash, A: Release + Clone, S: BuildHasher + Clone, B: Backend<K>> TryClone
    for HashSet<K, A, S, B>
{
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, ReserveError> {
        self.try_clone()
    }
}

impl<K: Hash + Eq, A: Release, S: BuildHasher + Default, B: Backend<K>> TryFromIterIn
    for HashSet<K, A, S, B>
{
    type Item = K;
    type Error<I: Iterator<Item = Self::Item>> = SetTryFromIterError<I, K, A, S, B>;

    fn try_from_iter_in<I: IntoIterator<Item = Self::Item>>(
        input: I,
        allocator: A,
    ) -> Result<Self, Self::Error<I::IntoIter>> {
        let mut set = Self::new_in(allocator);
        let mut remaining = input.into_iter();
        for key in remaining.by_ref() {
            if let Err(e) = set.map.collect_pair(key, ()) {
                return Err(CollectError::new(
                    e.error(),
                    set,
                    e.into_value().0,
                    remaining,
                ));
            }
        }
        Ok(set)
    }
}

impl<K: Hash + Eq, A: Release, S: BuildHasher, B: Backend<K>, P: BudgetPort<Rebuild>> TryExtend<K>
    for HashSet<K, A, S, B, P>
{
    fn try_extend<I: Iterator<Item = K>>(&mut self, input: &mut I) -> Result<(), PushError<K>> {
        self.try_extend(input)
    }
}

impl<K, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>> IntoIterator
    for HashSet<K, A, S, B, P>
{
    type Item = K;
    type IntoIter = SetIntoIter<K, A, B, P>;

    fn into_iter(self) -> Self::IntoIter {
        SetIntoIter(self.map.into_iter())
    }
}

impl<'a, K, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>> IntoIterator
    for &'a HashSet<K, A, S, B, P>
{
    type Item = &'a K;
    type IntoIter = SetIter<'a, K>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<K, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>> Iterator for SetIntoIter<K, A, B, P> {
    type Item = K;

    fn next(&mut self) -> Option<K> {
        self.0.next().map(|(k, _)| k)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<K, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>> ExactSizeIterator
    for SetIntoIter<K, A, B, P>
{
}

impl<K, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>> FusedIterator
    for SetIntoIter<K, A, B, P>
{
}

impl<K, A: Release, S, F: FnMut(&K) -> bool, B: Backend<K>, P: BudgetPort<Rebuild>> Iterator
    for SetExtractIf<'_, K, A, S, F, B, P>
{
    type Item = K;

    fn next(&mut self) -> Option<K> {
        self.map
            .extract_next(&mut self.cursor, |k, _| (self.predicate)(k))
            .map(|(k, _)| k)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.map.len()))
    }
}

impl<K, A: Release, S, F: FnMut(&K) -> bool, B: Backend<K>, P: BudgetPort<Rebuild>> FusedIterator
    for SetExtractIf<'_, K, A, S, F, B, P>
{
}

impl<K: fmt::Debug, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>> fmt::Debug
    for HashSet<K, A, S, B, P>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self).finish()
    }
}

impl<
    K: Hash + Eq,
    A: Release,
    S: BuildHasher,
    B: Backend<K>,
    P: BudgetPort<Rebuild>,
    D: Release,
    T: BuildHasher,
    C: Backend<K>,
    R: BudgetPort<Rebuild>,
> PartialEq<HashSet<K, D, T, C, R>> for HashSet<K, A, S, B, P>
{
    fn eq(&self, other: &HashSet<K, D, T, C, R>) -> bool {
        self.len() == other.len() && self.is_subset(other)
    }
}

impl<K: Hash + Eq, A: Release, S: BuildHasher, B: Backend<K>, P: BudgetPort<Rebuild>> Eq
    for HashSet<K, A, S, B, P>
{
}

#[cfg(feature = "panic-api")]
impl<K: Hash + Eq, A: Release, S: BuildHasher, B: Backend<K>, P: BudgetPort<Rebuild>> Extend<K>
    for HashSet<K, A, S, B, P>
{
    #[track_caller]
    fn extend<I: IntoIterator<Item = K>>(&mut self, input: I) {
        let mut iter = input.into_iter();
        if let Err(error) = self.try_extend(&mut iter) {
            let report =
                PanicReport::new(const { Site::new("HashSet::extend") }, error.panic_cause());
            drop(error);
            drop(iter);
            report.raise();
        }
    }
}

#[cfg(feature = "panic-api")]
impl<K: Hash + Eq, A: Release + Default, S: BuildHasher + Default, B: Backend<K>> FromIterator<K>
    for HashSet<K, A, S, B>
{
    #[track_caller]
    fn from_iter<I: IntoIterator<Item = K>>(input: I) -> Self {
        PanicReport::or_raise(
            <Self as TryFromIterIn>::try_from_iter(input),
            const { Site::new("HashSet::from_iter") },
        )
    }
}

#[cfg(feature = "inspect-ext")]
impl<K, A: Release, S, B: Backend<K>, P: BudgetPort<Rebuild>> Inspect for HashSet<K, A, S, B, P> {
    fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        self.map.inspect_set(out, parent);
    }
}

#[cfg(feature = "inspect-ext")]
impl<K, A: Release, S: BuildHasher, B: Backend<K>, P: BudgetPort<Rebuild>> HashSet<K, A, S, B, P> {
    /// Returns the stored key and records at most one lookup in the batch.
    pub fn get_observed<Q: Hash + Eq + ?Sized>(
        &self,
        key: &Q,
        samples: &mut LookupSamples<B, true>,
    ) -> Option<&K>
    where
        K: Borrow<Q>,
    {
        self.map.observed_pair(key, samples).map(|(k, _)| k)
    }
}

#[cfg(feature = "serde")]
impl<K, A, S, B, P> Serialize for HashSet<K, A, S, B, P>
where
    A: Release,
    B: Backend<K>,
    P: BudgetPort<Rebuild>,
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
