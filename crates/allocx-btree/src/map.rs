#[cfg(feature = "serde")]
use serde::{Serialize, Serializer, ser::SerializeMap};

use core::{
    borrow::Borrow,
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
    mem::replace,
    ops::{Range as RunRange, RangeBounds},
};

use allocx_core::{
    AllocatorAware, BuildInError, CollectError, CollectParts, NewIn, PushError, Release,
    ReserveError, TryClone, TryCloneIn, TryExtend, TryFromIterIn,
};

use crate::{
    BPlus,
    backend::{Backend, Detached, Root, Shape, State, TreeState},
    entry::EntryResult,
    iter::{ExtractIf, IntoIter, Iter, IterMut, Keys, Range, RangeMut, Values, ValuesMut},
    merge::Merge,
    plus::KeyWindow,
    run::{Run, RunEditError},
};

#[cfg(feature = "diagnostics")]
use crate::{Classic, backend::TreeStructure, classic::BTreeSearchStep};

#[cfg(feature = "panic-api")]
use crate::Entry;
#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicCause, PanicReport, Role, Site};
#[cfg(feature = "panic-api")]
use core::ops::Index;

/// The first invalid input or a failure to reserve the output tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SortedBuildCause {
    /// An empty slot was encountered.
    Missing {
        /// Zero-based offset of the empty slot.
        index: usize,
    },
    /// The key compares equal to the preceding key.
    Duplicate {
        /// Zero-based offset of the second key.
        index: usize,
    },
    /// The key sorts before its predecessor.
    Descending {
        /// Zero-based offset of the out-of-order key.
        index: usize,
    },
    /// Capacity or allocator failure after input validation.
    Reserve(ReserveError),
}

/// A sorted build failed before consuming any slots.
#[derive(Debug)]
pub struct SortedBuildError<A> {
    error: SortedBuildCause,
    allocator: A,
}

struct SortedSlots;

/// The committed result of inserting a pair.
#[derive(Debug)]
pub enum InsertOutcome<K, V> {
    /// The map now owns both inputs.
    Inserted,
    /// The stored key was preserved and the value replaced.
    Replaced {
        /// Equivalent incoming key, not stored.
        unused_key: K,
        /// Previous stored value.
        old_value: V,
    },
}

/// An insertion which failed before moving either input into the map.
#[derive(Debug)]
pub struct TreeInsertError<K, V> {
    error: ReserveError,
    key: K,
    value: V,
}

/// Why a range could not be constructed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RangeError {
    /// Start greater than end, or equal bounds both excluded.
    InvalidBounds,
}

/// An ordered map in an explicit allocation domain.
///
/// The default algorithm is a B+ tree. Use [`crate::Classic`] as the last
/// parameter to select a B tree whose internal nodes also store pairs.
pub struct BTreeMap<K, V, A: Release, B: Backend = BPlus> {
    tree: TreeState<K, V, A, B>,
}

/// Collection failure with the committed map, rejected item and remaining input.
pub type MapTryFromIterError<I, K, V, A, B = BPlus> = CollectError<BTreeMap<K, V, A, B>, (K, V), I>;
/// Resources returned by a failed streaming construction.
pub type MapTryFromIterErrorParts<I, K, V, A, B = BPlus> =
    CollectParts<BTreeMap<K, V, A, B>, (K, V), I>;

impl<A> SortedBuildError<A> {
    pub(crate) fn new(error: SortedBuildCause, allocator: A) -> Self {
        Self { error, allocator }
    }

    /// Reports the validation or reservation failure.
    pub const fn error(&self) -> SortedBuildCause {
        self.error
    }

    /// Borrows the original allocator handle.
    pub const fn allocator(&self) -> &A {
        &self.allocator
    }

    /// Recovers the failure and the original allocator handle.
    pub fn into_parts(self) -> (SortedBuildCause, A) {
        (self.error, self.allocator)
    }
}

impl SortedSlots {
    fn validate<T, K: Ord>(slots: &[Option<T>], key: fn(&T) -> &K) -> Result<(), SortedBuildCause> {
        let mut previous: Option<&K> = None;
        for (index, slot) in slots.iter().enumerate() {
            let current = key(slot.as_ref().ok_or(SortedBuildCause::Missing { index })?);
            if let Some(previous) = previous {
                match previous.cmp(current) {
                    Ordering::Less => {}
                    Ordering::Equal => return Err(SortedBuildCause::Duplicate { index }),
                    Ordering::Greater => return Err(SortedBuildCause::Descending { index }),
                }
            }
            previous = Some(current);
        }
        Ok(())
    }
}

#[cfg(feature = "panic-api")]
impl DescribePanic for RangeError {
    fn panic_cause(&self) -> PanicCause {
        match self {
            Self::InvalidBounds => PanicCause::invalid_bounds(),
        }
    }
}

#[cfg(feature = "panic-api")]
impl<K, V> DescribePanic for TreeInsertError<K, V> {
    fn panic_cause(&self) -> PanicCause {
        PanicCause::reserve(self.error())
    }
}

impl<K, V> TreeInsertError<K, V> {
    pub(crate) fn new(error: ReserveError, key: K, value: V) -> Self {
        Self { error, key, value }
    }

    /// Returns the failure cause.
    pub const fn error(&self) -> ReserveError {
        self.error
    }

    /// Returns both uncommitted inputs.
    pub fn into_inputs(self) -> (K, V) {
        (self.key, self.value)
    }
}

impl<K, V, A: Release> BTreeMap<K, V, A> {
    /// Creates an empty map with the default B+ engine, without allocating.
    pub fn new_in(allocator: A) -> Self {
        Self::with_backend_in(allocator)
    }

    /// Locates a half-open key window for one local replacement. The bounds
    /// are borrowed only during the search; the returned handle borrows the tree.
    #[inline]
    pub fn try_key_window(&mut self, lo: &K, hi: &K) -> Result<KeyWindow<'_, K, V, A>, RunEditError>
    where
        K: Ord,
    {
        KeyWindow::new(&mut self.tree, lo, hi)
    }

    /// Builds in a fresh default allocator handle using the B+ engine.
    pub fn try_from_iter<I>(items: I) -> Result<Self, MapTryFromIterError<I::IntoIter, K, V, A>>
    where
        I: IntoIterator<Item = (K, V)>,
        K: Ord,
        A: Default,
    {
        <Self as TryFromIterIn>::try_from_iter(items)
    }

    /// Builds a B+ map, retaining the partial result and pending input on failure.
    pub fn try_from_iter_in<I>(
        items: I,
        allocator: A,
    ) -> Result<Self, MapTryFromIterError<I::IntoIter, K, V, A>>
    where
        I: IntoIterator<Item = (K, V)>,
        K: Ord,
    {
        Self::try_from_iter_with_backend_in(items, allocator)
    }

    /// Linearly builds a B+ tree from strictly increasing, occupied slots.
    pub fn try_from_sorted_slots_in(
        input: &mut [Option<(K, V)>],
        allocator: A,
    ) -> Result<Self, SortedBuildError<A>>
    where
        K: Ord,
    {
        Self::try_from_sorted_slots_with_backend_in(input, allocator)
    }
}

impl<K, V, A: Release, B: Backend> BTreeMap<K, V, A, B> {
    /// Creates an empty map with the backend selected by this type.
    pub fn with_backend_in(allocator: A) -> Self {
        Self {
            tree: State::new(Root::empty(), allocator),
        }
    }

    /// Returns the number of stored key/value pairs.
    pub const fn len(&self) -> usize {
        self.tree.len()
    }

    /// Reports whether the map is empty.
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Borrows the allocator handle shared by all live nodes of this map.
    pub const fn allocator(&self) -> &A {
        self.tree.allocator()
    }

    #[cfg(test)]
    pub(crate) fn test_state(&self) -> &TreeState<K, V, A, B> {
        &self.tree
    }

    /// Reports live structure. Internal payload fields are absent on the B+ engine.
    #[cfg(feature = "diagnostics")]
    pub fn diagnostic_structure(&self) -> TreeStructure {
        B::structure(&self.tree)
    }

    /// Builds using the explicit engine and allocator, returning the prefix on failure.
    pub fn try_from_iter_with_backend_in<I>(
        items: I,
        allocator: A,
    ) -> Result<Self, MapTryFromIterError<I::IntoIter, K, V, A, B>>
    where
        I: IntoIterator<Item = (K, V)>,
        K: Ord,
    {
        <Self as TryFromIterIn>::try_from_iter_in(items, allocator)
    }

    /// Retains the first equivalent key and last successful value.
    /// On failure the committed prefix stays, and input is past the rejected pair.
    pub fn try_extend<I: Iterator<Item = (K, V)>>(
        &mut self,
        input: &mut I,
    ) -> Result<(), PushError<(K, V)>>
    where
        K: Ord,
    {
        for (key, value) in input {
            self.try_insert(key, value)
                .map_err(|error| PushError::new(error.error(), error.into_inputs()))?;
        }
        Ok(())
    }

    /// Returns an initialized value for the borrowed key, if present.
    #[inline]
    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        B::get(&self.tree, key)
    }

    /// Returns the actual stored key and its value.
    #[inline]
    pub fn get_key_value<Q: Ord + ?Sized>(&self, key: &Q) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
    {
        B::get_key_value(&self.tree, key)
    }

    #[inline]
    pub(crate) fn get_key<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&K>
    where
        K: Borrow<Q>,
    {
        B::get_key(&self.tree, key)
    }

    /// Exclusively borrows the value, leaving the ordering key untouched.
    #[inline]
    pub fn get_mut<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        B::get_mut(&mut self.tree, key)
    }

    /// Reports whether the borrowed key is present.
    #[inline]
    pub fn contains_key<Q: Ord + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        B::contains(&self.tree, key)
    }

    /// Prepares a cached entry, preserving the resource error and input on failure.
    pub fn try_entry(&mut self, key: K) -> EntryResult<'_, K, V, A, B>
    where
        K: Ord,
    {
        B::entry(&mut self.tree, key)
    }

    /// Returns the cached entry for this key, without searching twice.
    ///
    /// # Panics
    /// Panics if entry preparation fails.
    /// For a recoverable error use [`Self::try_entry`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn entry(&mut self, key: K) -> Entry<'_, K, V, A, B>
    where
        K: Ord,
    {
        PanicReport::or_raise(self.try_entry(key), const { Site::new("BTreeMap::entry") })
    }

    /// Inserts or replaces a pair. Allocation failure leaves the tree unchanged.
    #[inline]
    pub fn try_insert(
        &mut self,
        key: K,
        value: V,
    ) -> Result<InsertOutcome<K, V>, TreeInsertError<K, V>>
    where
        K: Ord,
    {
        B::insert(&mut self.tree, key, value)
    }

    /// Inserts a pair, returning any unused equal key and replaced value.
    ///
    /// # Panics
    /// Panics if insertion cannot reserve storage.
    /// For a recoverable error use [`Self::try_insert`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn insert(&mut self, key: K, value: V) -> InsertOutcome<K, V>
    where
        K: Ord,
    {
        PanicReport::or_raise(
            self.try_insert(key, value),
            const { Site::new("BTreeMap::insert") },
        )
    }

    /// Detaches the stored pair before returning it.
    #[inline]
    pub fn remove_entry<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
    {
        B::remove(&mut self.tree, key)
    }

    /// Detaches the pair, drops its key, and returns the value.
    pub fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        let (key, value) = self.remove_entry(key)?;
        drop(key);
        Some(value)
    }

    /// Borrows the least pair, if any.
    #[inline]
    pub fn first_key_value(&self) -> Option<(&K, &V)> {
        B::first(&self.tree)
    }

    /// Borrows the greatest pair, if any.
    #[inline]
    pub fn last_key_value(&self) -> Option<(&K, &V)> {
        B::last(&self.tree)
    }

    /// Removes and returns the least pair.
    #[inline]
    pub fn pop_first(&mut self) -> Option<(K, V)> {
        B::pop_first(&mut self.tree)
    }

    /// Removes and returns the greatest pair.
    #[inline]
    pub fn pop_last(&mut self) -> Option<(K, V)> {
        B::pop_last(&mut self.tree)
    }

    /// Traverses pairs in sorted order.
    #[inline]
    pub fn iter(&self) -> Iter<'_, K, V, B> {
        Iter::new(B::iter(self.tree.root()))
    }

    /// Traverses pairs, borrowing only the values exclusively.
    #[inline]
    pub fn iter_mut(&mut self) -> IterMut<'_, K, V, B> {
        IterMut::new(B::iter_mut(&mut self.tree))
    }

    /// Traverses keys in sorted order.
    pub fn keys(&self) -> Keys<'_, K, V, B> {
        self.iter().into()
    }

    /// Traverses values in key order.
    pub fn values(&self) -> Values<'_, K, V, B> {
        self.iter().into()
    }

    /// Traverses values exclusively in key order.
    pub fn values_mut(&mut self) -> ValuesMut<'_, K, V, B> {
        self.iter_mut().into()
    }

    /// Selects a double-ended range after validating its bounds.
    #[inline]
    pub fn try_range<Q: Ord + ?Sized, R: RangeBounds<Q>>(
        &self,
        bounds: R,
    ) -> Result<Range<'_, K, V, B>, RangeError>
    where
        K: Borrow<Q>,
    {
        B::range(&self.tree, bounds).map(Range::new)
    }

    /// Returns an ordered iterator over the selected entries.
    ///
    /// # Panics
    /// Panics if the range bounds are invalid.
    /// For a recoverable error use [`Self::try_range`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn range<Q: Ord + ?Sized, R: RangeBounds<Q>>(&self, bounds: R) -> Range<'_, K, V, B>
    where
        K: Borrow<Q>,
    {
        PanicReport::or_raise(
            self.try_range(bounds),
            const { Site::new("BTreeMap::range") },
        )
    }

    /// Selects a range whose value borrows are exclusive and visit distinct slots.
    #[inline]
    pub fn try_range_mut<Q: Ord + ?Sized, R: RangeBounds<Q>>(
        &mut self,
        bounds: R,
    ) -> Result<RangeMut<'_, K, V, B>, RangeError>
    where
        K: Borrow<Q>,
    {
        B::range_mut(&mut self.tree, bounds).map(RangeMut::new)
    }

    /// Returns an ordered iterator over the selected mutable entries.
    ///
    /// # Panics
    /// Panics if the range bounds are invalid.
    /// For a recoverable error use [`Self::try_range_mut`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn range_mut<Q: Ord + ?Sized, R: RangeBounds<Q>>(
        &mut self,
        bounds: R,
    ) -> RangeMut<'_, K, V, B>
    where
        K: Borrow<Q>,
    {
        PanicReport::or_raise(
            self.try_range_mut(bounds),
            const { Site::new("BTreeMap::range_mut") },
        )
    }

    /// Copies into a new allocator using the same tree engine, without comparing keys.
    pub fn try_clone_in<A2: Release>(
        &self,
        allocator: A2,
    ) -> Result<BTreeMap<K, V, A2, B>, ReserveError>
    where
        K: Clone,
        V: Clone,
    {
        let root = B::clone_root(&self.tree, &allocator)?;
        Ok(BTreeMap {
            tree: State::new(root, allocator),
        })
    }

    /// Copies using a cloned allocator handle.
    pub fn try_clone(&self) -> Result<Self, ReserveError>
    where
        K: Clone,
        V: Clone,
        A: Clone,
    {
        self.try_clone_in(self.allocator().clone())
    }

    /// Linearly builds in the selected engine. Returns the handle and every slot
    /// intact on validation or reservation failure; successful slots become None.
    pub fn try_from_sorted_slots_with_backend_in(
        input: &mut [Option<(K, V)>],
        allocator: A,
    ) -> Result<Self, SortedBuildError<A>>
    where
        K: Ord,
    {
        Self::from_slots(input, allocator, |pair| &pair.0, |pair| pair)
    }

    pub(crate) fn from_slots<T>(
        input: &mut [Option<T>],
        allocator: A,
        key: fn(&T) -> &K,
        parts: fn(T) -> (K, V),
    ) -> Result<Self, SortedBuildError<A>>
    where
        K: Ord,
    {
        if let Err(error) = SortedSlots::validate(input, key) {
            return Err(SortedBuildError::new(error, allocator));
        }
        let len = input.len();
        let mut prepare = || {
            let forest = B::reserve(&allocator, len)?;
            let mut slots = input.iter_mut();
            Ok(forest
                .fill(len, || slots.next()?.take().map(parts))
                .expect("validated slots match the reserved shape"))
        };
        match prepare() {
            Ok(root) => Ok(Self {
                tree: State::new(root, allocator),
            }),
            Err(error) => Err(SortedBuildError::new(
                SortedBuildCause::Reserve(error),
                allocator,
            )),
        }
    }

    /// Replaces the ordered physical ranks with strictly sorted, occupied slots.
    /// All comparisons and reservations precede detachment. On error every slot
    /// and the original map remain intact. On success all slots are empty. A
    /// panic destroying retired pairs occurs after publishing the replacement.
    /// This rebuild takes linear time and temporarily owns old and new nodes.
    pub fn try_replace_sorted_run(
        &mut self,
        old: RunRange<usize>,
        slots: &mut [Option<(K, V)>],
    ) -> Result<(), RunEditError>
    where
        K: Ord,
    {
        Run::replace::<K, V, A, B>(&mut self.tree, old, slots)
    }

    /// Moves the suffix into the specified domain while preserving the engine.
    /// Comparisons and both reservations finish before either tree is rebuilt.
    pub fn try_split_off_in<Q: Ord + ?Sized, A2: Release>(
        &mut self,
        pivot: &Q,
        right_allocator: A2,
    ) -> Result<BTreeMap<K, V, A2, B>, BuildInError<A2>>
    where
        K: Borrow<Q>,
    {
        if self
            .last_key_value()
            .is_none_or(|(key, _)| key.borrow() < pivot)
        {
            return Ok(BTreeMap::with_backend_in(right_allocator));
        }
        let left_len = self
            .keys()
            .take_while(|key| (*key).borrow() < pivot)
            .count();
        let right_len = self.len() - left_len;
        if right_len == 0 {
            return Ok(BTreeMap::with_backend_in(right_allocator));
        }
        match self.split_nodes(left_len, &right_allocator) {
            Ok(root) => Ok(BTreeMap {
                tree: State::new(root, right_allocator),
            }),
            Err(error) => Err(BuildInError::new(error, right_allocator)),
        }
    }

    fn split_nodes<A2: Release>(
        &mut self,
        left_len: usize,
        dest: &A2,
    ) -> Result<Root<B::Edge<K, V>>, ReserveError> {
        let len = self.len();
        let right_len = len - left_len;
        let (allocator, root) = self.tree.rebuild();
        let left = B::reserve(allocator, left_len)?;
        let right = B::reserve(dest, right_len)?;
        let mut old = B::detach(allocator, replace(root, Root::empty()), len);
        let kept = left
            .fill(left_len, || old.take())
            .expect("validated left split shape");
        let moved = right
            .fill(right_len, || old.take())
            .expect("validated right split shape");
        *root = kept;
        Ok(moved)
    }

    /// Moves the suffix into a cloned allocator handle.
    pub fn try_split_off<Q: Ord + ?Sized>(&mut self, pivot: &Q) -> Result<Self, ReserveError>
    where
        K: Borrow<Q>,
        A: Clone,
    {
        self.try_split_off_in(pivot, self.allocator().clone())
            .map_err(|e| e.error())
    }

    /// Rebuilds the ordered union in this domain and empties `other`.
    ///
    /// Equivalent keys keep the left key and right value. Before detachment,
    /// comparisons and reservations can fail without changing either tree.
    /// Conflicts are dropped after publication, so an unwind then does not
    /// restore the original trees.
    pub fn try_append<A2: Release>(
        &mut self,
        other: &mut BTreeMap<K, V, A2, B>,
    ) -> Result<(), ReserveError>
    where
        K: Ord,
    {
        if other.is_empty() {
            return Ok(());
        }
        let left_len = self.len();
        let right_len = other.len();
        let (allocator, root) = self.tree.rebuild();
        let mut plan = Merge::prepare(allocator, B::iter(root), other.iter())?;
        let output = B::reserve(allocator, plan.len())?;
        let (other_allocator, other_root) = other.tree.rebuild();
        let mut left = B::detach(allocator, replace(root, Root::empty()), left_len);
        let mut right = B::detach(
            other_allocator,
            replace(other_root, Root::empty()),
            right_len,
        );
        *root = output
            .fill(plan.len(), || plan.take(&mut left, &mut right))
            .expect("validated merge plan matches the reserved shape");
        drop(left);
        drop(right);
        plan.discard();
        Ok(())
    }

    /// Like `try_split_off`, but panics on reservation failure.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn split_off<Q: Ord + ?Sized>(&mut self, pivot: &Q) -> Self
    where
        K: Borrow<Q>,
        A: Clone,
    {
        PanicReport::or_raise(
            self.try_split_off(pivot),
            const { Site::new("BTreeMap::split_off") },
        )
    }

    /// Like `try_append`, but panics on reservation failure.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn append<A2: Release>(&mut self, other: &mut BTreeMap<K, V, A2, B>)
    where
        K: Ord,
    {
        PanicReport::or_raise(
            self.try_append(other),
            const { Site::new("BTreeMap::append") },
        )
    }

    /// Removes all pairs but retains the allocator.
    pub fn clear(&mut self) {
        B::clear(&mut self.tree);
    }

    /// Keeps pairs accepted by the predicate, with no node allocation.
    pub fn retain<F: FnMut(&K, &mut V) -> bool>(&mut self, mut predicate: F)
    where
        K: Ord,
    {
        for (key, value) in self.extract_if(|key, value| !predicate(key, value)) {
            drop(key);
            drop(value);
        }
    }

    /// Lazily removes pairs chosen by the predicate.
    pub fn extract_if<F: FnMut(&K, &mut V) -> bool>(
        &mut self,
        predicate: F,
    ) -> ExtractIf<'_, K, V, A, F, B> {
        ExtractIf::new(self.filter(), predicate)
    }

    pub(crate) fn filter(&mut self) -> B::Filter<'_, K, V, A> {
        B::filter(&mut self.tree)
    }
}

#[cfg(feature = "diagnostics")]
impl<K, V, A: Release> BTreeMap<K, V, A, Classic> {
    /// Reports each classic lookup step in root-to-terminal order.
    pub fn diagnostic_search<Q: Ord + ?Sized>(&self, query: &Q, visit: impl FnMut(BTreeSearchStep))
    where
        K: Borrow<Q>,
    {
        Classic::diagnostic_search(&self.tree, query, visit);
    }
}

impl<K, V, A: Release, B: Backend> AllocatorAware for BTreeMap<K, V, A, B> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<K, V, A: Release, B: Backend> NewIn for BTreeMap<K, V, A, B> {
    fn new_in(allocator: A) -> Self {
        Self::with_backend_in(allocator)
    }
}

impl<K: Clone, V: Clone, A: Release, B: Backend> TryCloneIn for BTreeMap<K, V, A, B> {
    type Cloned<A2: Release> = BTreeMap<K, V, A2, B>;

    fn try_clone_in<A2: Release>(&self, allocator: A2) -> Result<Self::Cloned<A2>, ReserveError> {
        self.try_clone_in(allocator)
    }
}

impl<K: Clone, V: Clone, A: Release + Clone, B: Backend> TryClone for BTreeMap<K, V, A, B> {
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        self.try_clone()
    }
}

impl<K: Ord, V, A: Release, B: Backend> TryExtend<(K, V)> for BTreeMap<K, V, A, B> {
    fn try_extend<I: Iterator<Item = (K, V)>>(
        &mut self,
        input: &mut I,
    ) -> Result<(), PushError<(K, V)>> {
        self.try_extend(input)
    }
}

impl<K: Ord, V, A: Release, B: Backend> TryFromIterIn for BTreeMap<K, V, A, B> {
    type Item = (K, V);
    type Error<I: Iterator<Item = Self::Item>> = MapTryFromIterError<I, K, V, A, B>;

    fn try_from_iter_in<I: IntoIterator<Item = Self::Item>>(
        input: I,
        allocator: A,
    ) -> Result<Self, Self::Error<I::IntoIter>> {
        let mut map = Self::with_backend_in(allocator);
        let mut remaining = input.into_iter();
        if let Err(error) = map.try_extend(&mut remaining) {
            return Err(MapTryFromIterError::new(
                error.error(),
                map,
                error.into_value(),
                remaining,
            ));
        }
        Ok(map)
    }
}

impl<K, V, A: Release, B: Backend> Drop for BTreeMap<K, V, A, B> {
    fn drop(&mut self) {
        self.clear();
    }
}

impl<K, V, A: Release, B: Backend> IntoIterator for BTreeMap<K, V, A, B> {
    type Item = (K, V);
    type IntoIter = IntoIter<K, V, A, B>;

    fn into_iter(self) -> Self::IntoIter {
        self.into()
    }
}

impl<'a, K, V, A: Release, B: Backend> IntoIterator for &'a BTreeMap<K, V, A, B> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V, B>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, K, V, A: Release, B: Backend> IntoIterator for &'a mut BTreeMap<K, V, A, B> {
    type Item = (&'a K, &'a mut V);
    type IntoIter = IterMut<'a, K, V, B>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<K, V, A: Release + Default, B: Backend> Default for BTreeMap<K, V, A, B> {
    fn default() -> Self {
        Self::with_backend_in(A::default())
    }
}

#[cfg(feature = "panic-api")]
impl<K: Ord, V, A: Release, B: Backend> Extend<(K, V)> for BTreeMap<K, V, A, B> {
    #[track_caller]
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, iter: I) {
        let mut iter = iter.into_iter();
        if let Err(error) = self.try_extend(&mut iter) {
            let report =
                PanicReport::new(const { Site::new("BTreeMap::extend") }, error.panic_cause());
            drop(error);
            drop(iter);
            report.raise();
        }
    }
}

#[cfg(feature = "panic-api")]
impl<K: Ord, V, A: Release + Default, B: Backend> FromIterator<(K, V)> for BTreeMap<K, V, A, B> {
    #[track_caller]
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        PanicReport::or_raise(
            Self::try_from_iter_with_backend_in(iter, A::default()),
            const { Site::new("BTreeMap::from_iter") },
        )
    }
}

impl<K: fmt::Debug, V: fmt::Debug, A: Release, B: Backend> fmt::Debug for BTreeMap<K, V, A, B> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_map().entries(self.iter()).finish()
    }
}

impl<K: PartialEq, V: PartialEq, A: Release, A2: Release, B: Backend, B2: Backend>
    PartialEq<BTreeMap<K, V, A2, B2>> for BTreeMap<K, V, A, B>
{
    fn eq(&self, other: &BTreeMap<K, V, A2, B2>) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl<K: Eq, V: Eq, A: Release, B: Backend> Eq for BTreeMap<K, V, A, B> {}

impl<K: PartialOrd, V: PartialOrd, A: Release, A2: Release, B: Backend, B2: Backend>
    PartialOrd<BTreeMap<K, V, A2, B2>> for BTreeMap<K, V, A, B>
{
    fn partial_cmp(&self, other: &BTreeMap<K, V, A2, B2>) -> Option<Ordering> {
        self.iter().partial_cmp(other.iter())
    }
}

impl<K: Ord, V: Ord, A: Release, B: Backend> Ord for BTreeMap<K, V, A, B> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.iter().cmp(other.iter())
    }
}

impl<K: Hash, V: Hash, A: Release, B: Backend> Hash for BTreeMap<K, V, A, B> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.len().hash(state);
        for (key, value) in self {
            key.hash(state);
            value.hash(state);
        }
    }
}

#[cfg(feature = "panic-api")]
impl<K: Borrow<Q> + Ord, V, A: Release, B: Backend, Q: Ord + ?Sized> Index<&Q>
    for BTreeMap<K, V, A, B>
{
    type Output = V;

    #[track_caller]
    fn index(&self, key: &Q) -> &Self::Output {
        match self.get(key) {
            Some(value) => value,
            None => PanicReport::raise(PanicReport::new(
                const { Site::new("BTreeMap::index") },
                PanicCause::missing(Role::Key),
            )),
        }
    }
}

// SAFETY: Both sealed engines uniquely own their tree, and the same moved allocator
// remains responsible for releases. The marker selects representation, not additional state.
unsafe impl<K: Send, V: Send, A: Release + Send, B: Backend> Send for BTreeMap<K, V, A, B> {}

// SAFETY: Both engines' shared operations read only initialized slots and allocator state.
unsafe impl<K: Sync, V: Sync, A: Release + Sync, B: Backend> Sync for BTreeMap<K, V, A, B> {}

#[cfg(feature = "serde")]
impl<K, V, A, B> Serialize for BTreeMap<K, V, A, B>
where
    A: Release,
    B: Backend,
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
