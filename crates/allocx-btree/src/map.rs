use core::{
    borrow::Borrow,
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
    ops::RangeBounds,
};

use allocx_core::{
    AllocatorAware, BuildInError, CollectError, CollectParts, NewIn, PushError, Release,
    ReserveError, TryClone, TryCloneIn, TryExtend, TryFromIterIn,
};

use crate::{
    build::{Built, Forest, SortedBuildError},
    entry::{Entry, TryEntryError},
    filter::{ExtractIf, Filter},
    iter::{Evacuation, IntoIter, Iter, IterMut, Keys, Range, RangeMut, Values, ValuesMut},
    merge::Merge,
    node::{NodeEdge, NodePtr},
    ops::TreeEditor,
    search::TreeSearch,
    storage::TreeStorage,
};

#[cfg(feature = "diagnostics")]
use crate::diagnostics::{BTreeDiagnostics, BTreeSearchStep, BTreeStructure};

#[cfg(feature = "panic-api")]
use core::{
    iter::{Extend, FromIterator},
    ops::Index,
};

#[derive(Debug)]
/// The result of inserting a key/value pair into a B-tree map.
pub enum InsertOutcome<K, V> {
    /// The key was absent and the pair was inserted.
    Inserted,
    /// The key was already present; the stored key remains and its value was replaced.
    Replaced {
        /// The new key that was not stored because an equal key already existed.
        unused_key: K,
        /// The value that was previously stored for the key.
        old_value: V,
    },
}

/// A failed map insertion that retains both input values.
#[derive(Debug)]
pub struct TreeInsertError<K, V> {
    error: ReserveError,
    key: K,
    value: V,
}

impl<K, V> TreeInsertError<K, V> {
    /// Returns the capacity or allocation error that prevented insertion.
    pub const fn error(&self) -> ReserveError {
        self.error
    }

    /// Recovers the key and value that were not inserted.
    pub fn into_inputs(self) -> (K, V) {
        (self.key, self.value)
    }

    pub(crate) fn new(error: ReserveError, key: K, value: V) -> Self {
        Self { error, key, value }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
/// Why a B-tree range could not be constructed.
pub enum RangeError {
    /// The start bound is greater than the end bound, or equal bounds are both excluded.
    InvalidBounds,
}

/// An ordered map backed by nodes in an explicitly supplied allocator domain.
pub struct BTreeMap<K, V, A: Release> {
    root: Option<NodeEdge<K, V>>,
    len: usize,
    height: usize,
    allocator: A,
}

/// Collection failure retaining the committed map, rejected item and input tail.
pub type TryFromIterError<I, K, V, A> = CollectError<BTreeMap<K, V, A>, (K, V), I>;
/// Named resources recovered from a failed map build.
pub type TryFromIterErrorParts<I, K, V, A> = CollectParts<BTreeMap<K, V, A>, (K, V), I>;

impl<K, V, A: Release> AllocatorAware for BTreeMap<K, V, A> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<K: Clone, V: Clone, A: Release> TryCloneIn for BTreeMap<K, V, A> {
    type Cloned<B: Release> = BTreeMap<K, V, B>;

    fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Self::Cloned<B>, ReserveError> {
        self.clone_storage_in(allocator)
    }
}

impl<K: Clone, V: Clone, A: Release + Clone> TryClone for BTreeMap<K, V, A> {
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        <Self as TryCloneIn>::try_clone_in(self, self.allocator().clone())
    }
}

impl<K, V, A: Release> NewIn for BTreeMap<K, V, A> {
    fn new_in(allocator: A) -> Self {
        Self::new_in(allocator)
    }
}

impl<K: Ord, V, A: Release> TryExtend<(K, V)> for BTreeMap<K, V, A> {
    fn try_extend<I: Iterator<Item = (K, V)>>(
        &mut self,
        input: &mut I,
    ) -> Result<(), PushError<(K, V)>> {
        BTreeMap::try_extend(self, input)
    }
}

impl<K: Ord, V, A: Release> TryFromIterIn for BTreeMap<K, V, A> {
    type Item = (K, V);
    type Error<I: Iterator<Item = Self::Item>> = TryFromIterError<I, K, V, A>;

    fn try_from_iter_in<I: IntoIterator<Item = Self::Item>>(
        input: I,
        allocator: A,
    ) -> Result<Self, Self::Error<I::IntoIter>> {
        let mut map = Self::new_in(allocator);
        let mut remaining = input.into_iter();
        if let Err(error) = map.try_extend(&mut remaining) {
            return Err(TryFromIterError::new(
                error.error(),
                map,
                error.into_value(),
                remaining,
            ));
        }
        Ok(map)
    }
}

impl<K, V, A: Release> BTreeMap<K, V, A> {
    fn root_view(&self) -> Option<NodePtr<K, V>> {
        self.root.as_ref().map(NodeEdge::view)
    }

    /// Creates an empty map without requesting node storage.
    pub fn new_in(allocator: A) -> Self {
        Self {
            root: None,
            len: 0,
            height: 0,
            allocator,
        }
    }

    /// Returns the number of key/value pairs.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns whether the map contains no pairs.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the allocator handle used for future node allocations and releases.
    pub const fn allocator(&self) -> &A {
        &self.allocator
    }

    /// Returns live node counts, tree height, and leaf/internal occupancy in a diagnostics build.
    #[cfg(feature = "diagnostics")]
    pub fn diagnostic_structure(&self) -> BTreeStructure {
        BTreeDiagnostics::measure_tree(self.root_view(), self.height)
    }

    /// Reports each lookup step in root-to-terminal order, without retaining a path.
    ///
    /// The last step is a hit or a leaf miss. An empty map calls no visitor.
    /// This is a separate diagnostic traversal, not instrumentation of normal reads.
    #[cfg(feature = "diagnostics")]
    pub fn diagnostic_search<Q: Ord + ?Sized>(&self, query: &Q, visit: impl FnMut(BTreeSearchStep))
    where
        K: Borrow<Q>,
    {
        TreeSearch::inspect(self.root_view(), query, visit);
    }

    /// Builds a map from an iterator using a fresh default allocator handle.
    pub fn try_from_iter<I>(items: I) -> Result<Self, TryFromIterError<I::IntoIter, K, V, A>>
    where
        I: IntoIterator<Item = (K, V)>,
        K: Ord,
        A: Default,
    {
        <Self as TryFromIterIn>::try_from_iter(items)
    }

    /// Builds a map in `allocator`, retaining the partial result and pending input on failure.
    pub fn try_from_iter_in<I>(
        items: I,
        allocator: A,
    ) -> Result<Self, TryFromIterError<I::IntoIter, K, V, A>>
    where
        I: IntoIterator<Item = (K, V)>,
        K: Ord,
    {
        <Self as TryFromIterIn>::try_from_iter_in(items, allocator)
    }

    /// Retains the first equal key and the last successful value.
    /// On failure, the committed prefix remains and `input` is just past the rejected item.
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

    /// Returns the value associated with `key`, if present.
    ///
    /// The query may be borrowed from a type compatible with the stored key.
    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        let (node, index) = TreeSearch::find(self.root_view(), key)?;
        // SAFETY: `find` returns a live initialized value slot in this shared map.
        Some(unsafe { &*node.value(index) })
    }

    /// Returns the stored key and value associated with `key`, if present.
    pub fn get_key_value<Q: Ord + ?Sized>(&self, key: &Q) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
    {
        let (node, index) = TreeSearch::find(self.root_view(), key)?;
        // SAFETY: `find` returns live initialized key and value slots in this map.
        Some(unsafe { (&*node.key(index), &*node.value(index)) })
    }

    /// Returns mutable access to the value associated with `key`, if present.
    pub fn get_mut<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        let (node, index) = TreeSearch::find(self.root_view(), key)?;
        // SAFETY: `&mut self` excludes other access and this is one initialized value slot.
        Some(unsafe { &mut *node.value_pointer(index) })
    }

    /// Reports whether an entry matching `key` exists.
    pub fn contains_key<Q: Ord + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        TreeSearch::find(self.root_view(), key).is_some()
    }

    /// Looks up `key` once and caches the path for a possible insertion.
    pub fn try_entry(&mut self, key: K) -> Result<Entry<'_, K, V, A>, TryEntryError<K>>
    where
        K: Ord,
    {
        Entry::new(self.editor(), key)
    }

    /// Inserts a pair, replacing the value for an equal key when one exists.
    ///
    /// On allocation failure the error retains the input key and value, and the map is unchanged.
    pub fn try_insert(
        &mut self,
        key: K,
        value: V,
    ) -> Result<InsertOutcome<K, V>, TreeInsertError<K, V>>
    where
        K: Ord,
    {
        self.editor().try_insert(key, value)
    }

    /// Removes and returns the stored key and value for `key`, if present.
    pub fn remove_entry<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
    {
        self.editor().remove_entry(key)
    }

    /// Removes the pair for `key` and returns its value, if present.
    pub fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        let (removed_key, value) = self.remove_entry(key)?;
        drop(removed_key);
        Some(value)
    }

    /// Returns the pair with the smallest key, if the map is not empty.
    pub fn first_key_value(&self) -> Option<(&K, &V)> {
        let mut node = self.root_view()?;
        while !node.is_leaf() {
            node = node.child(0)?;
        }
        if node.len() == 0 {
            return None;
        }
        // SAFETY: A non-empty root-to-leaf walk ends at an initialized first entry.
        Some(unsafe { (&*node.key(0), &*node.value(0)) })
    }

    /// Returns the pair with the largest key, if the map is not empty.
    pub fn last_key_value(&self) -> Option<(&K, &V)> {
        let mut node = self.root_view()?;
        while !node.is_leaf() {
            node = node.child(node.len())?;
        }
        let index = node.len().checked_sub(1)?;
        // SAFETY: A non-empty root-to-leaf walk ends at an initialized last entry.
        Some(unsafe { (&*node.key(index), &*node.value(index)) })
    }

    /// Removes and returns the pair with the smallest key.
    pub fn pop_first(&mut self) -> Option<(K, V)> {
        self.editor().pop_first()
    }

    /// Removes and returns the pair with the largest key.
    pub fn pop_last(&mut self) -> Option<(K, V)> {
        self.editor().pop_last()
    }

    /// Returns a double-ended iterator over pairs in key order.
    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter::new(self.root_view(), self.len)
    }

    /// Returns a double-ended iterator with mutable access to values in key order.
    pub fn iter_mut(&mut self) -> IterMut<'_, K, V> {
        IterMut::new(self.root_view(), self.len)
    }

    /// Returns an iterator over keys in key order.
    pub fn keys(&self) -> Keys<'_, K, V> {
        self.iter().into()
    }

    /// Returns an iterator over values in key order.
    pub fn values(&self) -> Values<'_, K, V> {
        self.iter().into()
    }

    /// Returns a mutable iterator over values in key order.
    pub fn values_mut(&mut self) -> ValuesMut<'_, K, V> {
        self.iter_mut().into()
    }

    /// Returns an iterator over pairs within `bounds`, in key order.
    ///
    /// Returns [`RangeError::InvalidBounds`] when the bounds are reversed or exclude the same key.
    pub fn try_range<Q, R>(&self, bounds: R) -> Result<Range<'_, K, V>, RangeError>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
        R: RangeBounds<Q>,
    {
        Range::new(self.root_view(), bounds)
    }

    /// Returns a double-ended iterator with mutable access to values selected by bounds.
    pub fn try_range_mut<Q, R>(&mut self, bounds: R) -> Result<RangeMut<'_, K, V>, RangeError>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
        R: RangeBounds<Q>,
    {
        RangeMut::new(self.root_view(), bounds)
    }

    /// Clones the map into a new, explicitly supplied allocator domain.
    ///
    /// The source is unchanged if allocation fails or a value clone unwinds.
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<BTreeMap<K, V, B>, ReserveError>
    where
        K: Clone,
        V: Clone,
    {
        <Self as TryCloneIn>::try_clone_in(self, allocator)
    }

    fn clone_storage_in<B: Release>(&self, allocator: B) -> Result<BTreeMap<K, V, B>, ReserveError>
    where
        K: Clone,
        V: Clone,
    {
        let root = match self.root_view() {
            Some(root) => Some(TreeStorage::clone_subtree(&allocator, root)?),
            None => None,
        };
        Ok(BTreeMap {
            root,
            len: self.len,
            height: self.height,
            allocator,
        })
    }

    /// Clones this map into a cloned allocator handle's domain.
    pub fn try_clone(&self) -> Result<Self, ReserveError>
    where
        K: Clone,
        V: Clone,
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
        match Forest::sorted(input, &allocator, key, parts) {
            Ok(built) => Ok(Self {
                root: built.root,
                height: built.height,
                len: input.len(),
                allocator,
            }),
            Err(error) => Err(SortedBuildError::new(error, allocator)),
        }
    }

    /// Keeps keys below the borrowed pivot and moves every other entry into
    /// a new map in the supplied domain. A missing pivot is allowed.
    ///
    /// Linear time. Both output shapes are reserved before moving anything;
    /// failure returns the supplied allocator and preserves the original tree.
    pub fn try_split_off_in<Q: Ord + ?Sized, B: Release>(
        &mut self,
        pivot: &Q,
        right_allocator: B,
    ) -> Result<BTreeMap<K, V, B>, BuildInError<B>>
    where
        K: Borrow<Q>,
    {
        if self
            .last_key_value()
            .is_none_or(|(key, _)| key.borrow() < pivot)
        {
            return Ok(BTreeMap::new_in(right_allocator));
        }
        let mut left_len = 0;
        for key in self.keys() {
            if key.borrow() >= pivot {
                break;
            }
            left_len += 1;
        }
        let len = self.len - left_len;
        if len == 0 {
            return Ok(BTreeMap::new_in(right_allocator));
        }
        match self.split_nodes(left_len, &right_allocator) {
            Ok(right) => Ok(BTreeMap {
                root: right.root,
                len,
                height: right.height,
                allocator: right_allocator,
            }),
            Err(error) => Err(BuildInError::new(error, right_allocator)),
        }
    }

    fn split_nodes<B: Release>(
        &mut self,
        left_len: usize,
        right_allocator: &B,
    ) -> Result<Built<K, V>, ReserveError> {
        let left = Forest::reserve(&self.allocator, left_len)?;
        let right = Forest::reserve(right_allocator, self.len - left_len)?;
        let mut old = Evacuation::detach(&self.allocator, &mut self.root, self.len);
        self.len = 0;
        self.height = 0;
        let kept = left.fill(|| old.take())?;
        let moved = right.fill(|| old.take())?;
        self.root = kept.root;
        self.height = kept.height;
        self.len = left_len;
        Ok(moved)
    }

    /// Splits in linear time using a cloned allocator for the returned map.
    /// On failure, the original map remains unchanged.
    pub fn try_split_off<Q: Ord + ?Sized>(&mut self, pivot: &Q) -> Result<Self, ReserveError>
    where
        K: Borrow<Q>,
        A: Clone,
    {
        self.try_split_off_in(pivot, self.allocator.clone())
            .map_err(|e| e.error())
    }

    /// Rebuilds the ordered union in this allocator and empties the other map.
    /// Equal keys retain this key and the other value.
    ///
    /// Linear time and temporary space. Reservation errors preserve both
    /// maps. Comparisons finish before movement; displaced keys and values
    /// are dropped after both maps are committed. If a destructor panics,
    /// remaining displaced values may leak, but neither map is rolled back.
    pub fn try_append<B: Release>(
        &mut self,
        other: &mut BTreeMap<K, V, B>,
    ) -> Result<(), ReserveError>
    where
        K: Ord,
    {
        if other.is_empty() {
            return Ok(());
        }
        let mut plan = Merge::prepare(&self.allocator, self.iter(), other.iter())?;
        let output = Forest::reserve(&self.allocator, plan.len())?;
        let mut left = Evacuation::detach(&self.allocator, &mut self.root, self.len);
        let mut right = Evacuation::detach(&other.allocator, &mut other.root, other.len);
        self.len = 0;
        self.height = 0;
        other.len = 0;
        other.height = 0;
        let built = output.fill(|| plan.take(&mut left, &mut right))?;
        self.root = built.root;
        self.height = built.height;
        self.len = plan.len();
        drop(left);
        drop(right);
        plan.discard();
        Ok(())
    }

    /// As try_split_off, but panics on reservation failure.
    #[cfg(feature = "panic-api")]
    pub fn split_off<Q: Ord + ?Sized>(&mut self, pivot: &Q) -> Self
    where
        K: Borrow<Q>,
        A: Clone,
    {
        self.try_split_off(pivot)
            .expect("map split allocation failed")
    }

    /// As try_append, but panics on reservation failure.
    #[cfg(feature = "panic-api")]
    pub fn append<B: Release>(&mut self, other: &mut BTreeMap<K, V, B>)
    where
        K: Ord,
    {
        self.try_append(other)
            .expect("map append allocation failed")
    }

    /// Removes all pairs while retaining the allocator handle.
    pub fn clear(&mut self) {
        self.editor().clear();
    }

    /// Keeps entries accepted by `predicate` and removes the rest without allocating.
    pub fn retain<F>(&mut self, mut predicate: F)
    where
        K: Ord,
        F: FnMut(&K, &mut V) -> bool,
    {
        let extracted = self.extract_if(|key, value| !predicate(key, value));
        for (key, value) in extracted {
            drop(key);
            drop(value);
        }
    }

    /// Lazily removes entries for which `predicate` returns `true`.
    pub fn extract_if<F>(&mut self, predicate: F) -> ExtractIf<'_, K, V, A, F>
    where
        F: FnMut(&K, &mut V) -> bool,
    {
        ExtractIf::new(self.filter(), predicate)
    }

    pub(crate) fn filter(&mut self) -> Filter<'_, K, V, A> {
        Filter::new(self.editor())
    }

    fn editor(&mut self) -> TreeEditor<'_, K, V, A> {
        TreeEditor::new(
            &self.allocator,
            &mut self.root,
            &mut self.len,
            &mut self.height,
        )
    }
}

impl<K, V, A: Release> Drop for BTreeMap<K, V, A> {
    fn drop(&mut self) {
        self.clear();
    }
}

impl<K, V, A: Release> IntoIterator for BTreeMap<K, V, A> {
    type Item = (K, V);
    type IntoIter = IntoIter<K, V, A>;

    fn into_iter(self) -> Self::IntoIter {
        self.into()
    }
}

impl<'a, K, V, A: Release> IntoIterator for &'a BTreeMap<K, V, A> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, K, V, A: Release> IntoIterator for &'a mut BTreeMap<K, V, A> {
    type Item = (&'a K, &'a mut V);
    type IntoIter = IterMut<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<K, V, A: Release> Default for BTreeMap<K, V, A>
where
    A: Default,
{
    fn default() -> Self {
        Self::new_in(A::default())
    }
}

#[cfg(feature = "panic-api")]
impl<K: Ord, V, A: Release> Extend<(K, V)> for BTreeMap<K, V, A> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, iter: I) {
        let mut input = iter.into_iter();
        if let Err(error) = self.try_extend(&mut input) {
            drop(error);
            panic!("B-tree map extension failed to allocate a node");
        }
    }
}

#[cfg(feature = "panic-api")]
impl<K, V, A: Release> FromIterator<(K, V)> for BTreeMap<K, V, A>
where
    K: Ord,
    A: Default,
{
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        match Self::try_from_iter(iter) {
            Ok(map) => map,
            Err(error) => {
                drop(error);
                panic!("B-tree map construction failed to allocate a node");
            }
        }
    }
}

impl<K, V, A: Release> fmt::Debug for BTreeMap<K, V, A>
where
    K: fmt::Debug,
    V: fmt::Debug,
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_map().entries(self.iter()).finish()
    }
}

impl<K, V, A: Release, B: Release> PartialEq<BTreeMap<K, V, B>> for BTreeMap<K, V, A>
where
    K: PartialEq,
    V: PartialEq,
{
    fn eq(&self, other: &BTreeMap<K, V, B>) -> bool {
        self.len == other.len && self.iter().eq(other.iter())
    }
}

impl<K, V, A: Release> Eq for BTreeMap<K, V, A>
where
    K: Eq,
    V: Eq,
{
}

impl<K, V, A: Release, B: Release> PartialOrd<BTreeMap<K, V, B>> for BTreeMap<K, V, A>
where
    K: PartialOrd,
    V: PartialOrd,
{
    fn partial_cmp(&self, other: &BTreeMap<K, V, B>) -> Option<Ordering> {
        self.iter().partial_cmp(other.iter())
    }
}

impl<K, V, A: Release> Ord for BTreeMap<K, V, A>
where
    K: Ord,
    V: Ord,
{
    fn cmp(&self, other: &Self) -> Ordering {
        self.iter().cmp(other.iter())
    }
}

impl<K, V, A: Release> Hash for BTreeMap<K, V, A>
where
    K: Hash,
    V: Hash,
{
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.len.hash(state);
        for (key, value) in self {
            key.hash(state);
            value.hash(state);
        }
    }
}

#[cfg(feature = "panic-api")]
impl<K, V, A: Release, Q: Ord + ?Sized> Index<&Q> for BTreeMap<K, V, A>
where
    K: Borrow<Q> + Ord,
{
    type Output = V;

    fn index(&self, key: &Q) -> &Self::Output {
        self.get(key).expect("no entry found for key")
    }
}

// SAFETY: The map uniquely owns every node and payload; moving the allocator handle preserves its
// allocation domain, and `Send` on all owned types permits exclusive access on the new thread.
unsafe impl<K: Send, V: Send, A: Release + Send> Send for BTreeMap<K, V, A> {}

// SAFETY: Shared map access only reads initialized keys and values; requiring `Sync` for payloads
// and allocator makes those reads valid across threads.
unsafe impl<K: Sync, V: Sync, A: Release + Sync> Sync for BTreeMap<K, V, A> {}

#[cfg(test)]
mod tests {
    use core::{
        cell::Cell,
        cmp::Ordering,
        mem::size_of,
        num::NonZeroUsize,
        ops::Bound,
        ptr::eq,
        sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
    };
    use std::{
        collections::BTreeMap as OracleMap,
        panic::{AssertUnwindSafe, catch_unwind},
        vec::Vec,
    };

    use allocx_core::{
        Inspect, InspectCounter, InspectNode, InspectOutput, MemoryStats, Release, ReserveError,
    };
    use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

    use crate::{
        BTreeMap, Entry, InsertOutcome,
        node::{MAX_KEYS, MIN_KEYS, NodePtr},
        search::{SearchPath, SearchResult, TreeSearch},
    };

    use super::RangeError;

    #[cfg(feature = "diagnostics")]
    use crate::BTreeDiagnostics;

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

    struct KeyBounds<'a, K> {
        lower: Option<&'a K>,
        upper: Option<&'a K>,
    }

    struct TreeFacts {
        leaf_depth: Option<usize>,
    }

    struct PanicKey<'a> {
        value: i32,
        panic: &'a Cell<bool>,
    }

    struct DropKey<'a> {
        value: i32,
        drops: &'a Cell<usize>,
    }

    struct DropValue<'a>(&'a Cell<usize>);

    struct ClonePanicKey<'a> {
        value: i32,
        clones: &'a Cell<usize>,
        panic_at: usize,
        drops: &'a Cell<usize>,
    }

    struct PanicDropValue<'a> {
        panic: &'a Cell<bool>,
        drops: &'a Cell<usize>,
    }

    struct CountedKey<'a> {
        value: i32,
        comparisons: &'a Cell<usize>,
    }

    #[derive(Clone)]
    struct CloneOnly;

    struct ZeroValue;

    static ZERO_VALUE_DROPS: AtomicUsize = AtomicUsize::new(0);

    impl PartialEq for PanicKey<'_> {
        fn eq(&self, other: &Self) -> bool {
            self.value == other.value
        }
    }

    impl Eq for PanicKey<'_> {}

    impl PartialOrd for PanicKey<'_> {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    impl Ord for PanicKey<'_> {
        fn cmp(&self, other: &Self) -> Ordering {
            if self.panic.get() || other.panic.get() {
                panic!("injected comparison panic");
            }
            self.value.cmp(&other.value)
        }
    }

    impl PartialEq for DropKey<'_> {
        fn eq(&self, other: &Self) -> bool {
            self.value == other.value
        }
    }

    impl Eq for DropKey<'_> {}

    impl PartialOrd for DropKey<'_> {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    impl Ord for DropKey<'_> {
        fn cmp(&self, other: &Self) -> Ordering {
            self.value.cmp(&other.value)
        }
    }

    impl Drop for DropKey<'_> {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
        }
    }

    impl Drop for DropValue<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    impl Clone for ClonePanicKey<'_> {
        fn clone(&self) -> Self {
            let clones = self.clones.get() + 1;
            self.clones.set(clones);
            assert_ne!(clones, self.panic_at, "injected clone panic");
            Self {
                value: self.value,
                clones: self.clones,
                panic_at: self.panic_at,
                drops: self.drops,
            }
        }
    }

    impl PartialEq for ClonePanicKey<'_> {
        fn eq(&self, other: &Self) -> bool {
            self.value == other.value
        }
    }

    impl Eq for ClonePanicKey<'_> {}

    impl PartialOrd for ClonePanicKey<'_> {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    impl Ord for ClonePanicKey<'_> {
        fn cmp(&self, other: &Self) -> Ordering {
            self.value.cmp(&other.value)
        }
    }

    impl Drop for ClonePanicKey<'_> {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
        }
    }

    impl Drop for PanicDropValue<'_> {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
            assert!(!self.panic.replace(false), "injected value drop panic");
        }
    }

    impl PartialEq for CountedKey<'_> {
        fn eq(&self, other: &Self) -> bool {
            self.value == other.value
        }
    }

    impl Eq for CountedKey<'_> {}

    impl PartialOrd for CountedKey<'_> {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    impl Ord for CountedKey<'_> {
        fn cmp(&self, other: &Self) -> Ordering {
            self.comparisons.set(self.comparisons.get() + 1);
            self.value.cmp(&other.value)
        }
    }

    impl Drop for ZeroValue {
        fn drop(&mut self) {
            ZERO_VALUE_DROPS.fetch_add(1, AtomicOrdering::Relaxed);
        }
    }

    fn allocator() -> ModelAllocator {
        match ModelAllocator::new(ModelConfig {
            region_bytes: 2_000_000,
            max_alignment: 128,
            max_metadata_records: 512,
        }) {
            Ok(allocator) => allocator,
            Err(error) => panic!("model allocator setup failed: {error}"),
        }
    }

    fn validate_node<K: Ord, V>(
        node: NodePtr<K, V>,
        is_root: bool,
        depth: usize,
        bounds: KeyBounds<'_, K>,
        facts: &mut TreeFacts,
    ) -> usize {
        let len = node.len();
        assert!(len <= MAX_KEYS);
        assert!(is_root || len >= MIN_KEYS);
        assert!(!is_root || len > 0);
        if !node.is_leaf() {
            assert!(!is_root || len >= 1);
        }
        let mut entries = len;
        let mut child_index = 0;
        if node.is_leaf() {
            match facts.leaf_depth {
                Some(leaf_depth) => assert_eq!(leaf_depth, depth),
                None => facts.leaf_depth = Some(depth),
            }
        } else {
            while child_index <= len {
                let lower = if child_index == 0 {
                    bounds.lower
                } else {
                    // SAFETY: `child_index - 1` is in the initialized key prefix.
                    Some(unsafe { &*node.key(child_index - 1) })
                };
                let upper = if child_index == len {
                    bounds.upper
                } else {
                    // SAFETY: `child_index` is in the initialized key prefix.
                    Some(unsafe { &*node.key(child_index) })
                };
                let child = match node.child(child_index) {
                    Some(child) => child,
                    None => panic!("internal child slot is missing"),
                };
                entries +=
                    validate_node(child, false, depth + 1, KeyBounds { lower, upper }, facts);
                child_index += 1;
            }
        }
        let mut index = 0;
        while index < len {
            // SAFETY: Keys in the active prefix are initialized by the representation invariant.
            let key = unsafe { &*node.key(index) };
            if let Some(lower) = bounds.lower {
                assert!(lower < key);
            }
            if let Some(upper) = bounds.upper {
                assert!(key < upper);
            }
            if index > 0 {
                // SAFETY: Both keys are in the initialized prefix.
                assert!(unsafe { &*node.key(index - 1) } < key);
            }
            index += 1;
        }
        entries
    }

    fn validate<K: Ord, V, A: Release>(map: &BTreeMap<K, V, A>) {
        assert_eq!(map.root_view().is_none(), map.len == 0);
        if let Some(root) = map.root_view() {
            let mut facts = TreeFacts { leaf_depth: None };
            let entries = validate_node(
                root,
                true,
                0,
                KeyBounds {
                    lower: None,
                    upper: None,
                },
                &mut facts,
            );
            assert_eq!(entries, map.len);
            assert_eq!(facts.leaf_depth, Some(map.height));
        }
    }

    fn assert_same_shape<K, V>(left: NodePtr<K, V>, right: NodePtr<K, V>) {
        assert_eq!(left.is_leaf(), right.is_leaf());
        assert_eq!(left.len(), right.len());
        if !left.is_leaf() {
            let mut index = 0;
            while index <= left.len() {
                let Some(left_child) = left.child(index) else {
                    panic!("source internal node is missing a child");
                };
                let Some(right_child) = right.child(index) else {
                    panic!("cloned internal node is missing a child");
                };
                assert_same_shape(left_child, right_child);
                index += 1;
            }
        }
    }

    fn compare_contents<A: Release>(map: &BTreeMap<i32, i32, A>, oracle: &OracleMap<i32, i32>) {
        let actual: Vec<(i32, i32)> = map.iter().map(|(key, value)| (*key, *value)).collect();
        let expected: Vec<(i32, i32)> = oracle.iter().map(|(key, value)| (*key, *value)).collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn randomized_insert_remove_and_iteration_preserve_btree_invariants() {
        let mut map = BTreeMap::new_in(allocator());
        let mut oracle = OracleMap::new();
        let mut state = 0x4D59_5DF4_D0F3_3173_u64;
        let mut step: i32 = 0;
        #[cfg(miri)]
        let operation_count = 64;
        #[cfg(not(miri))]
        let operation_count = 6000;
        while step < operation_count {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let key = ((state >> 21) % 2048) as i32;
            if state & 3 != 0 {
                let value = key.wrapping_mul(17).wrapping_add(step);
                let outcome = map.try_insert(key, value);
                let previous = oracle.insert(key, value);
                match outcome {
                    Ok(InsertOutcome::Inserted) => assert_eq!(previous, None),
                    Ok(InsertOutcome::Replaced {
                        unused_key,
                        old_value,
                    }) => {
                        assert_eq!(unused_key, key);
                        assert_eq!(previous, Some(old_value));
                    }
                    Err(_) => panic!("insertion unexpectedly failed"),
                }
            } else {
                assert_eq!(map.remove_entry(&key), oracle.remove_entry(&key));
            }
            if step % 19 == 0 {
                validate(&map);
                compare_contents(&map, &oracle);
            }
            step += 1;
        }
        validate(&map);
        compare_contents(&map, &oracle);
        while !oracle.is_empty() {
            let removed = if oracle.len() % 2 == 0 {
                map.pop_first()
            } else {
                map.pop_last()
            };
            let expected = if oracle.len() % 2 == 0 {
                oracle.pop_first()
            } else {
                oracle.pop_last()
            };
            assert_eq!(removed, expected);
            validate(&map);
        }
        assert!(map.is_empty());
    }

    #[test]
    fn failed_root_growth_releases_reserved_nodes_and_preserves_inputs() {
        let mut oracle = OracleMap::new();
        for key in 0..MAX_KEYS as i32 {
            oracle.insert(key, key * 3);
        }
        for failed_request in [2, 3] {
            let fail_on_request = match NonZeroUsize::new(failed_request) {
                Some(request) => request,
                None => panic!("the injected request number must be non-zero"),
            };
            let allocator = FaultInjectingAllocator::new(allocator(), Some(fail_on_request));
            let mut map = BTreeMap::new_in(allocator);
            for key in 0..MAX_KEYS as i32 {
                assert!(map.try_insert(key, key * 3).is_ok());
            }
            let Some(root_before) = map.root_view() else {
                panic!("the full tree must have a root");
            };
            let live_blocks_before = inner_stats(map.allocator()).live_blocks();

            let full_key = MAX_KEYS as i32;
            let error = match map.try_insert(full_key, full_key * 3) {
                Ok(_) => panic!("the selected node reservation must fail"),
                Err(error) => error,
            };
            assert_eq!(error.into_inputs(), (full_key, full_key * 3));
            let Some(root_after) = map.root_view() else {
                panic!("a failed insertion must preserve the root");
            };
            assert_same_shape(root_before, root_after);
            validate(&map);
            compare_contents(&map, &oracle);
            assert_eq!(map.len(), MAX_KEYS);
            assert_eq!(
                inner_stats(map.allocator()).live_blocks(),
                live_blocks_before
            );
            assert_eq!(map.allocator().requests_seen(), failed_request);
        }
    }

    #[test]
    fn root_split_handles_every_leaf_insertion_position() {
        for missing in 0..MAX_KEYS as i32 + 1 {
            let mut map = BTreeMap::new_in(allocator());
            let mut oracle = OracleMap::new();
            for key in 0..MAX_KEYS as i32 + 1 {
                if key != missing {
                    assert!(map.try_insert(key, key * 3).is_ok());
                    oracle.insert(key, key * 3);
                }
            }
            assert!(matches!(
                map.try_insert(missing, missing * 3),
                Ok(InsertOutcome::Inserted)
            ));
            oracle.insert(missing, missing * 3);
            validate(&map);
            compare_contents(&map, &oracle);
        }
    }

    #[test]
    fn two_level_split_preserves_every_child_edge_and_promoted_value() {
        for edge in 0..=MAX_KEYS {
            if cfg!(miri) && edge != MIN_KEYS {
                continue;
            }
            let mut map = BTreeMap::new_in(FaultInjectingAllocator::new(allocator(), None));
            let mut oracle = OracleMap::new();
            // Ascending keys make 16 leaves and a full 15-slot root.
            for k in (0..128).map(|i| i * 32) {
                map.try_insert(k, k).expect("build");
                oracle.insert(k, k);
            }
            let root = map.root_view().expect("root");
            assert_eq!(root.len(), MAX_KEYS);
            let leaf = root.child(edge).expect("target child");
            let first = edge as i32 * 8 * 32;
            // Fill just this child. Leave the median vacant so its value
            // will travel up one or (at child seven) two levels.
            let gap = first + MIN_KEYS as i32;
            for k in (first + 1..)
                .filter(|&k| k != gap)
                .take(MAX_KEYS - leaf.len())
            {
                map.try_insert(k, k).expect("fill child");
                oracle.insert(k, k);
            }
            assert_eq!(leaf.len(), MAX_KEYS);
            let before = map.allocator().requests_seen();
            let Entry::Vacant(entry) = map.try_entry(gap).expect("preflight") else {
                panic!("median is absent");
            };
            *entry.try_insert(gap).expect("cascade") += 1;
            assert_eq!(map.allocator().requests_seen(), before + 3);
            assert_eq!(map.height, 2);
            oracle.insert(gap, gap + 1);
            validate(&map);
            compare_contents(&map, &oracle);
            // This key now sits in an internal node, not its former leaf.
            assert_eq!(map.remove_entry(&gap), oracle.remove_entry(&gap));
            validate(&map);
            compare_contents(&map, &oracle);
        }
    }

    #[test]
    fn ordinary_insert_rolls_back_every_reservation_before_cascading() {
        for (count, needed) in [(0, 1), (23, 1), (135, 3)] {
            let mut base = BTreeMap::new_in(FaultInjectingAllocator::new(allocator(), None));
            for k in 0..count {
                base.try_insert(k, k).expect("baseline");
            }
            let requests = base.allocator().requests_seen();
            for offset in 1..=needed {
                let mut map = BTreeMap::new_in(FaultInjectingAllocator::new(
                    allocator(),
                    NonZeroUsize::new(requests + offset),
                ));
                for k in 0..count {
                    map.try_insert(k, k).expect("build");
                }
                let root = map.root_view();
                let live = inner_stats(map.allocator()).live_blocks();
                let error = map.try_insert(count, -1).expect_err("fail this allocation");
                assert_eq!(error.into_inputs(), (count, -1));
                assert_eq!(map.height, base.height);
                assert_eq!(map.len, base.len);
                assert!(map.iter().eq(base.iter()));
                assert_eq!(inner_stats(map.allocator()).live_blocks(), live);
                if let Some(previous) = root {
                    let current = map.root_view().expect("nonempty");
                    assert!(previous.ptr_eq(current));
                    assert_same_shape(current, base.root_view().expect("same input"));
                }
                validate(&map);
                map.try_insert(count, -1).expect("retry");
                validate(&map);
            }
        }
    }

    #[test]
    fn wide_tail_removal_and_predecessor_collapse_preserve_ownership() {
        let drops = Cell::new(0);
        let mut map = BTreeMap::new_in(FaultInjectingAllocator::new(allocator(), None));
        let mut oracle = OracleMap::new();
        for i in 0..=MAX_KEYS as u64 {
            let (k, v) = ([i; 4], [!i; 4]);
            assert!(map.try_insert(k, (v, DropValue(&drops))).is_ok());
            oracle.insert(k, v);
        }
        let requests = map.allocator().requests_seen();
        let root = map.root_view().expect("split root");
        assert_eq!(map.height, 1);

        // The last slot needs neither a shift nor a repair. Then both
        // leaves are at MIN_KEYS, so removing the separator via its
        // predecessor must merge the two leaves and collapse the root.
        for step in 0..=MAX_KEYS {
            let key = match step {
                0 => [MAX_KEYS as u64; 4],
                1 => [MIN_KEYS as u64; 4],
                _ => *oracle.keys().nth(oracle.len() / 2).expect("middle"),
            };
            let (k, (v, owned)) = map.remove_entry(&key).expect("stored");
            assert_eq!(Some((k, v)), oracle.remove_entry(&key));
            assert_eq!(drops.get(), step);
            drop(owned);
            assert_eq!(drops.get(), step + 1);
            assert!(map.iter().map(|(k, (v, _))| (k, v)).eq(oracle.iter()));
            assert_eq!(map.allocator().requests_seen(), requests);
            if step == 0 {
                assert!(map.root_view().expect("same root").ptr_eq(root));
            } else {
                assert_eq!(map.height, 0);
            }
            validate(&map);
        }
        assert_eq!(inner_stats(map.allocator()).live_blocks(), Some(0));
    }

    #[test]
    fn non_splitting_insert_does_not_request_an_allocation() {
        let allocator = FaultInjectingAllocator::new(allocator(), None);
        let mut map = BTreeMap::new_in(allocator);
        for key in 0..MIN_KEYS as i32 {
            assert!(map.try_insert(key, key).is_ok());
        }
        let requests_before = map.allocator().requests_seen();
        assert!(matches!(
            map.try_insert(MIN_KEYS as i32, MIN_KEYS as i32),
            Ok(InsertOutcome::Inserted)
        ));
        assert_eq!(map.allocator().requests_seen(), requests_before);
        validate(&map);
    }

    #[test]
    fn node_pointer_uses_one_machine_word() {
        assert_eq!(size_of::<NodePtr<u8, u8>>(), size_of::<usize>());
    }

    #[test]
    fn binary_search_and_range_iteration_bound_key_comparisons() {
        let comparisons = Cell::new(0);
        let mut small_map = BTreeMap::new_in(allocator());
        for value in 0..MAX_KEYS as i32 {
            assert!(
                small_map
                    .try_insert(
                        CountedKey {
                            value: value * 2,
                            comparisons: &comparisons,
                        },
                        value,
                    )
                    .is_ok()
            );
        }
        for value in 0..=MAX_KEYS as i32 * 2 - 1 {
            comparisons.set(0);
            let query = CountedKey {
                value,
                comparisons: &comparisons,
            };
            assert_eq!(
                small_map.get(&query).copied(),
                (value % 2 == 0).then_some(value / 2)
            );
            let comparison_bound = usize::BITS as usize - MAX_KEYS.leading_zeros() as usize;
            assert!(comparisons.get() <= comparison_bound);
        }

        let mut map = BTreeMap::new_in(allocator());
        for value in 0..128 {
            assert!(
                map.try_insert(
                    CountedKey {
                        value,
                        comparisons: &comparisons,
                    },
                    value,
                )
                .is_ok()
            );
        }
        let lower = CountedKey {
            value: 17,
            comparisons: &comparisons,
        };
        let upper = CountedKey {
            value: 109,
            comparisons: &comparisons,
        };
        let mut range = match map.try_range((Bound::Included(&lower), Bound::Excluded(&upper))) {
            Ok(range) => range,
            Err(_) => panic!("valid counted-key range was rejected"),
        };
        comparisons.set(0);
        let mut count = 0;
        while count < 20 {
            assert!(range.next().is_some());
            assert!(range.next_back().is_some());
            count += 1;
        }
        assert_eq!(comparisons.get(), 0);
    }

    #[test]
    fn split_planning_can_read_the_path_backwards_without_consuming_it() {
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..256 {
            assert!(map.try_insert(key, key).is_ok());
        }

        let mut reverse_path = SearchPath::new();
        let mut consumed_path = SearchPath::new();
        for path in [&mut reverse_path, &mut consumed_path] {
            assert!(matches!(
                TreeSearch::search(map.root_view(), &256, path),
                SearchResult::Vacant { .. }
            ));
        }

        let mut offset = 0;
        loop {
            match (reverse_path.frame_from_end(offset), consumed_path.pop()) {
                (Some(reverse_frame), Some(consumed_frame)) => {
                    assert!(reverse_frame.node().ptr_eq(consumed_frame.node()));
                    assert_eq!(reverse_frame.child_index(), consumed_frame.child_index());
                }
                (None, None) => break,
                _ => panic!("reverse indexing and path consumption must agree"),
            }
            offset += 1;
        }
        assert!(reverse_path.frame_from_end(usize::MAX).is_none());
    }

    #[test]
    fn clone_allocation_failure_releases_partial_tree_and_preserves_source() {
        let mut source = BTreeMap::new_in(allocator());
        for key in 0..128 {
            assert!(source.try_insert(key, key * 7).is_ok());
        }
        let failing_allocator = FaultInjectingAllocator::new(allocator(), NonZeroUsize::new(3));
        assert!(source.try_clone_in(&failing_allocator).is_err());
        assert_eq!(failing_allocator.requests_seen(), 3);
        assert_eq!(inner_stats(&failing_allocator).live_blocks(), Some(0));
        assert_eq!(source.len(), 128);
        for key in 0..128 {
            assert_eq!(source.get(&key), Some(&(key * 7)));
        }
        validate(&source);
        let clone = match source.try_clone_in(allocator()) {
            Ok(clone) => clone,
            Err(error) => panic!("clone allocation failed after failure test: {error}"),
        };
        assert_eq!(clone.height, source.height);
        assert!(source.iter().eq(clone.iter()));
        let (Some(source_root), Some(clone_root)) = (source.root_view(), clone.root_view()) else {
            panic!("non-empty tree clone must have a root");
        };
        assert_same_shape(source_root, clone_root);
        validate(&clone);
    }

    #[test]
    fn clone_panic_drops_the_initialized_clone_prefix() {
        let clones = Cell::new(0);
        let clone_drops = Cell::new(0);
        let mut source = BTreeMap::new_in(allocator());
        for value in 0..32 {
            assert!(
                source
                    .try_insert(
                        ClonePanicKey {
                            value,
                            clones: &clones,
                            panic_at: 9,
                            drops: &clone_drops,
                        },
                        value,
                    )
                    .is_ok()
            );
        }
        let result = catch_unwind(AssertUnwindSafe(|| source.try_clone_in(allocator())));
        assert!(result.is_err());
        assert_eq!(clones.get(), 9);
        assert_eq!(clone_drops.get(), 8);
        assert_eq!(source.len(), 32);
        validate(&source);
    }

    #[test]
    fn clear_leaves_internal_tree_empty_when_payload_drop_panics() {
        let panic = Cell::new(true);
        let drops = Cell::new(0);
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..64 {
            assert!(
                map.try_insert(
                    key,
                    PanicDropValue {
                        panic: &panic,
                        drops: &drops,
                    },
                )
                .is_ok()
            );
        }
        let result = catch_unwind(AssertUnwindSafe(|| map.clear()));
        assert!(result.is_err());
        assert!(map.is_empty());
        assert_eq!(drops.get(), 1);
        assert_eq!(map.allocator().inspect_stats().live_blocks(), Some(0));
        let drops_after_clear = drops.get();
        drop(map);
        assert_eq!(drops.get(), drops_after_clear);
    }

    #[test]
    fn ranges_validate_bounds_and_support_interleaved_iteration() {
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..128 {
            assert!(map.try_insert(key, key * 2).is_ok());
        }
        let mut range = match map.try_range((Bound::Excluded(22), Bound::Included(31))) {
            Ok(range) => range,
            Err(_) => panic!("valid range was rejected"),
        };
        assert_eq!(range.next().map(|entry| *entry.0), Some(23));
        assert_eq!(range.next_back().map(|entry| *entry.0), Some(31));
        assert_eq!(range.next_back().map(|entry| *entry.0), Some(30));
        assert_eq!(range.next().map(|entry| *entry.0), Some(24));
        assert_eq!(range.count(), 5);
        assert!(matches!(
            map.try_range((Bound::Excluded(10), Bound::Excluded(10))),
            Err(RangeError::InvalidBounds)
        ));
        let mut singleton = match map.try_range((Bound::Included(31), Bound::Included(31))) {
            Ok(range) => range,
            Err(_) => panic!("single-key range was rejected"),
        };
        assert_eq!(singleton.next().map(|entry| *entry.0), Some(31));
        assert_eq!(singleton.next_back(), None);
        let mut empty = match map.try_range((Bound::Excluded(31), Bound::Included(31))) {
            Ok(range) => range,
            Err(_) => panic!("valid empty range was rejected"),
        };
        assert_eq!(empty.next(), None);
        assert_eq!(empty.next_back(), None);
    }

    #[test]
    fn mutable_double_ended_iteration_yields_each_value_once() {
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..40 {
            assert!(map.try_insert(key, key).is_ok());
        }
        {
            let mut iter = map.iter_mut();
            let Some((first_key, first_value)) = iter.next() else {
                panic!("the first entry must exist");
            };
            let Some((last_key, last_value)) = iter.next_back() else {
                panic!("the last entry must exist");
            };
            assert_eq!((*first_key, *last_key), (0, 39));
            *first_value += 100;
            *last_value += 200;
            assert_eq!(iter.len(), 38);
            for (_, value) in iter {
                *value += 1;
            }
        }
        assert_eq!(map.get(&0), Some(&100));
        assert_eq!(map.get(&39), Some(&239));
        assert_eq!(map.get(&20), Some(&21));
    }

    #[test]
    fn comparison_panic_happens_before_any_tree_mutation() {
        let panic = Cell::new(false);
        let mut map = BTreeMap::new_in(allocator());
        for value in 0..32 {
            assert!(
                map.try_insert(
                    PanicKey {
                        value,
                        panic: &panic
                    },
                    value
                )
                .is_ok()
            );
        }
        let blocks_before = map.allocator().inspect_stats().live_blocks();
        panic.set(true);
        let result = catch_unwind(AssertUnwindSafe(|| {
            map.try_insert(
                PanicKey {
                    value: 35,
                    panic: &panic,
                },
                35,
            )
        }));
        panic.set(false);
        assert!(result.is_err());
        assert_eq!(map.len(), 32);
        assert_eq!(map.allocator().inspect_stats().live_blocks(), blocks_before);
        validate(&map);
        panic.set(true);
        let removal_result = catch_unwind(AssertUnwindSafe(|| {
            map.remove_entry(&PanicKey {
                value: 12,
                panic: &panic,
            })
        }));
        panic.set(false);
        assert!(removal_result.is_err());
        assert_eq!(map.len(), 32);
        assert_eq!(map.allocator().inspect_stats().live_blocks(), blocks_before);
        validate(&map);
        let mut expected = 0;
        for (key, _) in map.iter() {
            assert_eq!(key.value, expected);
            expected += 1;
        }
        assert_eq!(expected, 32);
    }

    #[test]
    fn deletion_rebalances_without_allocating_and_releases_empty_nodes() {
        let fault = FaultInjectingAllocator::new(allocator(), None);
        let mut map = BTreeMap::new_in(fault);
        #[cfg(miri)]
        let entry_count = 64;
        #[cfg(not(miri))]
        let entry_count = 512;
        for key in 0..entry_count {
            assert!(matches!(
                map.try_insert(key, key),
                Ok(InsertOutcome::Inserted)
            ));
        }
        let requests_before = map.allocator().requests_seen();
        for key in 0..entry_count {
            assert_eq!(map.remove_entry(&key), Some((key, key)));
            if key % 31 == 0 {
                validate(&map);
            }
        }
        assert_eq!(map.allocator().requests_seen(), requests_before);
        assert!(map.is_empty());
        assert_eq!(inner_stats(map.allocator()).live_blocks(), Some(0));
    }

    #[test]
    fn clear_and_map_drop_destroy_each_payload_once_and_release_nodes() {
        let key_drops = Cell::new(0);
        let value_drops = Cell::new(0);
        {
            let mut map = BTreeMap::new_in(allocator());
            for value in 0..64 {
                assert!(
                    map.try_insert(
                        DropKey {
                            value,
                            drops: &key_drops,
                        },
                        DropValue(&value_drops),
                    )
                    .is_ok()
                );
            }
            map.clear();
            assert!(map.is_empty());
            assert_eq!(key_drops.get(), 64);
            assert_eq!(value_drops.get(), 64);
            assert_eq!(map.allocator().inspect_stats().live_blocks(), Some(0));
            for value in 0..32 {
                assert!(
                    map.try_insert(
                        DropKey {
                            value,
                            drops: &key_drops,
                        },
                        DropValue(&value_drops),
                    )
                    .is_ok()
                );
            }
        }
        assert_eq!(key_drops.get(), 96);
        assert_eq!(value_drops.get(), 96);
    }

    #[test]
    fn zero_sized_values_keep_logical_slots_during_mutable_iteration_and_drop() {
        ZERO_VALUE_DROPS.store(0, AtomicOrdering::Relaxed);
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..MAX_KEYS as i32 {
            assert!(map.try_insert(key, ZeroValue).is_ok());
        }
        {
            let mut iter = map.iter_mut();
            let Some((_, first_value)) = iter.next() else {
                panic!("the first ZST value must exist");
            };
            let Some((_, last_value)) = iter.next_back() else {
                panic!("the last ZST value must exist");
            };
            assert!(eq(first_value, last_value));
            for _ in iter {}
        }
        drop(map);
        assert_eq!(ZERO_VALUE_DROPS.load(AtomicOrdering::Relaxed), MAX_KEYS);
    }

    #[test]
    fn cloning_an_empty_map_does_not_require_ordering_keys() {
        let map = BTreeMap::<CloneOnly, (), _>::new_in(allocator());
        let clone = match map.try_clone_in(allocator()) {
            Ok(clone) => clone,
            Err(_) => panic!("an empty map clone must not allocate or compare keys"),
        };
        assert!(clone.is_empty());
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn diagnostics_count_split_and_underflow_repair_events() {
        BTreeDiagnostics::reset();
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..256 {
            assert!(map.try_insert(key, key).is_ok());
        }
        assert!(BTreeDiagnostics::snapshot().splits > 0);
        BTreeDiagnostics::reset();
        for key in 0..256 {
            assert!(map.remove(&key).is_some());
        }
        let repairs = BTreeDiagnostics::snapshot();
        assert!(repairs.borrows + repairs.merges > 0);
    }

    #[test]
    fn entry_allocation_failure_returns_inputs_and_restores_every_reservation() {
        // 135 ascending entries fill the rightmost leaf and all 15 root slots.
        let count = if cfg!(miri) { 15 } else { 135 };
        let mut probe = BTreeMap::new_in(FaultInjectingAllocator::new(allocator(), None));
        for key in 0..count {
            assert!(probe.try_insert(key, key).is_ok());
        }
        let request = probe.allocator().requests_seen();
        probe.try_insert(count, count).expect("trigger cascade");
        let reserved = probe.allocator().requests_seen() - request;
        assert_eq!(reserved, if cfg!(miri) { 2 } else { 3 });
        for offset in 1..=reserved {
            let mut map = BTreeMap::new_in(FaultInjectingAllocator::new(
                allocator(),
                NonZeroUsize::new(request + offset),
            ));
            for key in 0..count {
                assert!(map.try_insert(key, key).is_ok());
            }
            let before = inner_stats(map.allocator()).live_blocks();
            let root = map.root_view().expect("full root");
            let Entry::Vacant(entry) = map.try_entry(count).expect("vacant") else {
                panic!("key absent")
            };
            let error = entry.try_insert(-1).expect_err("fail selected reservation");
            assert_eq!(error.into_inputs(), (count, -1));
            assert_eq!(inner_stats(map.allocator()).live_blocks(), before);
            assert!(map.root_view().is_some_and(|node| node.ptr_eq(root)));
            assert!(map.keys().copied().eq(0..count));
            validate(&map);
            let Entry::Vacant(entry) = map.try_entry(count).expect("retry") else {
                panic!("key absent")
            };
            *entry.try_insert(-1).expect("retry") = count;
            assert_eq!(map.get(&count), Some(&count));
            validate(&map);
        }
    }

    #[test]
    fn mixed_entry_and_filter_edits_match_an_ordered_oracle() {
        let count = if cfg!(miri) { 38 } else { 1499 };
        let rounds = if cfg!(miri) { 1 } else { 12 };
        for seed in 0..rounds {
            let mut map = BTreeMap::new_in(FaultInjectingAllocator::new(allocator(), None));
            let mut oracle = OracleMap::new();
            for i in 0..count {
                let key = match seed % 3 {
                    0 => i,
                    1 => count - 1 - i,
                    _ => (i * 173 + seed) % count,
                };
                let Entry::Vacant(entry) = map.try_entry(key).expect("lookup") else {
                    panic!("unique")
                };
                *entry.try_insert(0).expect("reserve") = key * 3;
                oracle.insert(key, key * 3);
            }
            validate(&map);
            compare_contents(&map, &oracle);
            let requests = map.allocator().requests_seen();
            for i in (seed..count).step_by(19) {
                let Entry::Occupied(entry) = map.try_entry(i).expect("lookup") else {
                    panic!("present")
                };
                assert_eq!(Some(entry.remove_entry()), oracle.remove_entry(&i));
            }
            for modulus in [17, 5, 3, 2, 1] {
                let mut expected = oracle.keys().copied().collect::<Vec<_>>().into_iter();
                let predicate = |key: i32| (key * 11 + seed) % modulus == 0;
                let removed = map
                    .extract_if(|key, value| {
                        assert_eq!(expected.next(), Some(*key));
                        *value += 1;
                        predicate(*key)
                    })
                    .collect::<Vec<_>>();
                assert_eq!(expected.next(), None);
                let mut selected = Vec::new();
                oracle.retain(|key, value| {
                    *value += 1;
                    if predicate(*key) {
                        selected.push((*key, *value));
                        false
                    } else {
                        true
                    }
                });
                assert_eq!(removed, selected);
                validate(&map);
                compare_contents(&map, &oracle);
            }
            assert!(map.is_empty());
            assert_eq!(map.allocator().requests_seen(), requests);
            assert_eq!(inner_stats(map.allocator()).live_blocks(), Some(0));
        }
    }

    #[test]
    fn dropping_a_partially_consumed_map_drops_every_owned_value_once() {
        let drops = Cell::new(0);
        let domain = FaultInjectingAllocator::new(allocator(), None);
        let mut map = BTreeMap::new_in(&domain);
        for key in 0..36 {
            assert!(map.try_insert(key, DropValue(&drops)).is_ok());
        }
        let mut iter = map.into_iter();
        let first = iter.next().expect("first");
        let last = iter.next_back().expect("last");
        assert_eq!((first.0, last.0), (0, 35));
        assert_eq!(iter.len(), 34);
        drop(iter);
        assert_eq!(drops.get(), 34);
        assert_eq!(inner_stats(&domain).live_blocks(), Some(0));
        drop((first, last));
        assert_eq!(drops.get(), 36);
    }

    #[test]
    fn sorted_slots_meet_each_occupancy_boundary() {
        let sizes: &[usize] = if cfg!(miri) {
            &[0, 1, 16, 65]
        } else {
            &[
                0, 1, 7, 8, 15, 16, 17, 31, 32, 33, 63, 64, 65, 255, 256, 257, 4031, 4032, 4033,
                4096,
            ]
        };
        for &len in sizes {
            let mut slots: Vec<_> = (0..len).map(|i| Some((2 * i, i))).collect();
            let Ok(mut map) = BTreeMap::try_from_sorted_slots_in(&mut slots, allocator()) else {
                panic!("valid sorted slots");
            };
            assert!(slots.iter().all(Option::is_none));
            validate(&map);
            let mut width = if len == 0 { 0 } else { len / 16 + 1 };
            let mut height = 0;
            while width > 1 {
                height += 1;
                width = width.div_ceil(16);
            }
            assert_eq!(map.height, height);
            assert!(
                map.iter()
                    .map(|(&k, &v)| (k, v))
                    .eq((0..len).map(|i| (2 * i, i)))
            );
            assert!(map.try_insert(1, 100).is_ok());
            validate(&map);
            assert_eq!(map.remove(&1), Some(100));
            validate(&map);
            let mut remaining = len;
            while remaining != 0 {
                remaining -= 1;
                assert_eq!(map.pop_last(), Some((2 * remaining, remaining)));
            }
            validate(&map);
        }
    }

    #[test]
    fn rebuild_failures_keep_roots_and_both_allocation_domains() {
        let n = if cfg!(miri) { 17 } else { 133 };
        let a = allocator();
        let b = allocator();
        // Fail (1) the left split, (2) the right split after preparing
        // the left, and (3) each plan/conflict/output request in append.
        for operation in 0..3 {
            let mut attempts = 0;
            for request in 1..=96 {
                let left = FaultInjectingAllocator::new(
                    &a,
                    NonZeroUsize::new(if operation == 1 { 0 } else { request }),
                );
                let right = FaultInjectingAllocator::new(
                    &b,
                    NonZeroUsize::new(if operation == 1 { request } else { 0 }),
                );
                let mut slots: Vec<_> = (0..n).map(|i| Some((i * 2, i))).collect();
                let Ok(mut map) = BTreeMap::try_from_sorted_slots_in(&mut slots, &left) else {
                    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
                    continue;
                };
                let mut slots: Vec<_> = (0..n).map(|i| Some((i * 3, -i))).collect();
                let Ok(mut other) = BTreeMap::try_from_sorted_slots_in(&mut slots, &b) else {
                    panic!("second tree")
                };
                let old = map.root_view().expect("source root");
                let second = other.root_view().expect("second root");
                let a_before = a.inspect_stats();
                let b_before = b.inspect_stats();
                let succeeded = if operation == 2 {
                    map.try_append(&mut other).is_ok()
                } else {
                    match map.try_split_off_in(&n, &right) {
                        Ok(tail) => {
                            validate(&tail);
                            assert!(
                                tail.keys()
                                    .copied()
                                    .eq((0..n).map(|i| i * 2).filter(|&k| k >= n))
                            );
                            true
                        }
                        Err(e) => {
                            let (cause, allocator) = e.into_parts();
                            assert!(matches!(cause, ReserveError::Alloc(_)));
                            assert!(eq(allocator, &right));
                            false
                        }
                    }
                };
                validate(&map);
                validate(&other);
                if succeeded {
                    assert!(attempts > 0);
                    break;
                }
                attempts += 1;
                assert!(old.ptr_eq(map.root_view().expect("source remains")));
                assert!(second.ptr_eq(other.root_view().expect("second remains")));
                assert!(
                    map.iter()
                        .map(|(&k, &v)| (k, v))
                        .eq((0..n).map(|i| (i * 2, i)))
                );
                assert!(
                    other
                        .iter()
                        .map(|(&k, &v)| (k, v))
                        .eq((0..n).map(|i| (i * 3, -i)))
                );
                assert_eq!(a.inspect_stats().live_blocks(), a_before.live_blocks());
                assert_eq!(b.inspect_stats().live_blocks(), b_before.live_blocks());
                assert_eq!(
                    a.inspect_stats().live_requested_bytes(),
                    a_before.live_requested_bytes()
                );
                assert_eq!(
                    b.inspect_stats().live_requested_bytes(),
                    b_before.live_requested_bytes()
                );
                assert!(request < 96);
            }
            assert_eq!(a.inspect_stats().live_blocks(), Some(0));
            assert_eq!(b.inspect_stats().live_blocks(), Some(0));
        }
    }

    #[test]
    fn rebuilt_trees_keep_contiguous_ranges_and_own_only_their_edges() {
        let n = if cfg!(miri) { 67 } else { 257 };
        let a = allocator();
        let b = allocator();
        let mut map = BTreeMap::new_in(&a);
        for i in 0..n {
            let k = (i * 31 % n) * 2;
            map.try_insert(k, k).expect("shuffled insert");
        }
        for pivot in [-1, 1, n, 2 * n - 2, 2 * n] {
            let Ok(mut tail) = map.try_split_off_in(&pivot, &b) else {
                panic!("split")
            };
            validate(&map);
            validate(&tail);
            assert!(
                map.keys()
                    .copied()
                    .eq((0..n).map(|i| i * 2).filter(|&k| k < pivot))
            );
            assert!(
                tail.keys()
                    .copied()
                    .eq((0..n).map(|i| i * 2).filter(|&k| k >= pivot))
            );
            for (k, v) in tail.try_range_mut(..).expect("valid range") {
                *v = *k + 1;
            }
            map.try_append(&mut tail).expect("append");
            validate(&map);
            validate(&tail);
            assert_eq!(map.len(), n as usize);
            assert_eq!(b.inspect_stats().live_blocks(), Some(0));
            for i in 0..n {
                assert!(map.contains_key(&(2 * i)));
            }
        }
    }
}
