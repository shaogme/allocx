mod entry;

pub use self::entry::{Entry, ExtractIf, OccupiedEntry, TryEntryError, VacantEntry};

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
    iter::{Evacuation, IntoIter, Iter, IterMut, Keys, Range, RangeMut, Values, ValuesMut},
    merge::Merge,
    node::{MAX_HEIGHT, NodeEdge, NodePtr},
    prepared_insertion::PreparedEntry,
    search::{SearchResult, TreeSearch},
    storage::TreeStorage,
    tree_editor::TreeEditor,
};

#[cfg(feature = "diagnostics")]
use crate::diagnostics::{BPlusDiagnostics, BPlusTreeStructure};

#[cfg(feature = "panic-api")]
use core::{
    iter::{Extend, FromIterator},
    ops::Index,
};

/// The result of inserting a key/value pair into a B+ tree map.
#[derive(Debug)]
pub enum InsertOutcome<K, V> {
    /// The key was absent and the pair was inserted.
    Inserted,
    /// The key was already present; the stored key remains and its value was replaced.
    Replaced {
        /// The input key that was not stored.
        unused_key: K,
        /// The value previously stored for the matching key.
        old_value: V,
    },
}

/// A failed B+ map insertion that retains both input values.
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

/// Why a B+ tree range could not be constructed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RangeError {
    /// The start bound is greater than the end bound, or equal bounds are both excluded.
    InvalidBounds,
}

/// An ordered map whose key/value entries live only in B+ tree leaves.
pub struct BPlusTreeMap<K, V, A: Release> {
    root: Option<NodeEdge<K, V>>,
    len: usize,
    height: usize,
    allocator: A,
}

/// Collection failure retaining the committed map, rejected item and input tail.
pub type TryFromIterError<I, K, V, A> = CollectError<BPlusTreeMap<K, V, A>, (K, V), I>;
/// Named resources recovered from a failed map build.
pub type TryFromIterErrorParts<I, K, V, A> = CollectParts<BPlusTreeMap<K, V, A>, (K, V), I>;

impl<K, V, A: Release> AllocatorAware for BPlusTreeMap<K, V, A> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<K: Clone, V: Clone, A: Release> TryCloneIn for BPlusTreeMap<K, V, A> {
    type Cloned<B: Release> = BPlusTreeMap<K, V, B>;

    fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Self::Cloned<B>, ReserveError> {
        self.clone_storage_in(allocator)
    }
}

impl<K: Clone, V: Clone, A: Release + Clone> TryClone for BPlusTreeMap<K, V, A> {
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        <Self as TryCloneIn>::try_clone_in(self, self.allocator().clone())
    }
}

impl<K, V, A: Release> NewIn for BPlusTreeMap<K, V, A> {
    fn new_in(allocator: A) -> Self {
        Self::new_in(allocator)
    }
}

impl<K: Ord, V, A: Release> TryExtend<(K, V)> for BPlusTreeMap<K, V, A> {
    fn try_extend<I: Iterator<Item = (K, V)>>(
        &mut self,
        input: &mut I,
    ) -> Result<(), PushError<(K, V)>> {
        BPlusTreeMap::try_extend(self, input)
    }
}

impl<K: Ord, V, A: Release> TryFromIterIn for BPlusTreeMap<K, V, A> {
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

impl<K, V, A: Release> BPlusTreeMap<K, V, A> {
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

    fn editor(&mut self) -> TreeEditor<'_, K, V, A> {
        TreeEditor::new(
            &self.allocator,
            &mut self.root,
            &mut self.len,
            &mut self.height,
        )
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
    pub fn diagnostic_structure(&self) -> BPlusTreeStructure {
        BPlusDiagnostics::measure_tree(self.root_view(), self.height)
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

    /// Returns the value associated with key, if present.
    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        let (leaf, index) = TreeSearch::find(self.root_view(), key)?;
        // SAFETY: Search found an initialized value slot in this shared map.
        Some(unsafe { &*leaf.value_pointer(index) })
    }

    /// Returns the stored key and value associated with key, if present.
    pub fn get_key_value<Q: Ord + ?Sized>(&self, key: &Q) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
    {
        let (leaf, index) = TreeSearch::find(self.root_view(), key)?;
        // SAFETY: Search found initialized key and value slots in this shared map.
        Some(unsafe { (&*leaf.key_pointer(index), &*leaf.value_pointer(index)) })
    }

    pub(crate) fn get_key<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&K>
    where
        K: Borrow<Q>,
    {
        let (leaf, index) = TreeSearch::find(self.root_view(), key)?;
        // SAFETY: Search found an initialized key slot in this shared map.
        Some(unsafe { &*leaf.key_pointer(index) })
    }

    /// Returns mutable access to the value associated with key, if present.
    pub fn get_mut<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        let (leaf, index) = TreeSearch::find(self.root_view(), key)?;
        // SAFETY: The exclusive map borrow excludes aliases to this initialized value slot.
        Some(unsafe { &mut *leaf.value_pointer(index) })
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
        let prepared = self
            .editor()
            .try_prepare_entry(key)
            .map_err(|(error, key)| TryEntryError::new(error, key))?;
        match prepared {
            PreparedEntry::Occupied {
                unused_key,
                location,
            } => {
                drop(unused_key);
                Ok(Entry::Occupied(OccupiedEntry::new(location)))
            }
            PreparedEntry::Vacant(insertion) => Ok(Entry::Vacant(VacantEntry::new(insertion))),
        }
    }

    /// Inserts a pair or replaces the value stored for an equal key.
    ///
    /// Allocation failure returns the input key and value without changing the map. All key
    /// comparisons happen before node mutation.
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

    /// Removes and returns the stored key and value for key, if present.
    pub fn remove_entry<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
    {
        self.editor().remove_entry(key)
    }

    /// Removes the pair for key and returns its value, if present.
    pub fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        let (key, value) = self.remove_entry(key)?;
        drop(key);
        Some(value)
    }

    /// Returns the pair with the smallest key, if the map is not empty.
    pub fn first_key_value(&self) -> Option<(&K, &V)> {
        let mut node = self.root_view()?;
        loop {
            if let Some(leaf) = node.leaf() {
                if leaf.len() == 0 {
                    return None;
                }
                // SAFETY: A non-empty tree ends at a leaf with initialized entries.
                return Some(unsafe { (&*leaf.key_pointer(0), &*leaf.value_pointer(0)) });
            }
            node = node.internal()?.child(0)?;
        }
    }

    /// Returns the pair with the largest key, if the map is not empty.
    pub fn last_key_value(&self) -> Option<(&K, &V)> {
        let mut node = self.root_view()?;
        loop {
            if let Some(leaf) = node.leaf() {
                let index = leaf.len().checked_sub(1)?;
                // SAFETY: A non-empty tree ends at a leaf with initialized entries.
                return Some(unsafe { (&*leaf.key_pointer(index), &*leaf.value_pointer(index)) });
            }
            let internal = node.internal()?;
            node = internal.child(internal.len())?;
        }
    }

    /// Removes and returns the pair with the smallest key.
    pub fn pop_first(&mut self) -> Option<(K, V)> {
        self.editor().pop_first()
    }

    /// Removes and returns the pair with the largest key.
    pub fn pop_last(&mut self) -> Option<(K, V)> {
        self.editor().pop_last()
    }

    /// Returns a double-ended iterator over all entries in key order.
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

    /// Returns a double-ended iterator over entries selected by bounds.
    pub fn try_range<Q, R>(&self, bounds: R) -> Result<Range<'_, K, V>, RangeError>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
        R: RangeBounds<Q>,
    {
        Range::try_new(self.root_view(), bounds)
    }

    /// Returns a double-ended iterator with mutable access to values selected by bounds.
    pub fn try_range_mut<Q, R>(&mut self, bounds: R) -> Result<RangeMut<'_, K, V>, RangeError>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
        R: RangeBounds<Q>,
    {
        RangeMut::try_new(self.root_view(), bounds)
    }

    /// Clones the map into a new explicitly supplied allocator domain.
    ///
    /// The source is unchanged if allocation fails or a key/value clone unwinds.
    pub fn try_clone_in<B: Release>(
        &self,
        allocator: B,
    ) -> Result<BPlusTreeMap<K, V, B>, ReserveError>
    where
        K: Clone,
        V: Clone,
    {
        <Self as TryCloneIn>::try_clone_in(self, allocator)
    }

    fn clone_storage_in<B: Release>(
        &self,
        allocator: B,
    ) -> Result<BPlusTreeMap<K, V, B>, ReserveError>
    where
        K: Clone,
        V: Clone,
    {
        let root = self
            .root_view()
            .map(|root| TreeStorage::clone_subtree(&allocator, root))
            .transpose()?;
        Ok(BPlusTreeMap {
            root,
            len: self.len,
            height: self.height.min(MAX_HEIGHT),
            allocator,
        })
    }

    /// Clones the map using a cloned allocator handle for its new allocation domain.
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
    ) -> Result<BPlusTreeMap<K, V, B>, BuildInError<B>>
    where
        K: Borrow<Q>,
    {
        if self
            .last_key_value()
            .is_none_or(|(key, _)| key.borrow() < pivot)
        {
            return Ok(BPlusTreeMap::new_in(right_allocator));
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
            return Ok(BPlusTreeMap::new_in(right_allocator));
        }
        match self.split_nodes(left_len, &right_allocator) {
            Ok(right) => Ok(BPlusTreeMap {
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
        other: &mut BPlusTreeMap<K, V, B>,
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
    pub fn append<B: Release>(&mut self, other: &mut BPlusTreeMap<K, V, B>)
    where
        K: Ord,
    {
        self.try_append(other)
            .expect("map append allocation failed")
    }

    /// Removes all entries while retaining the allocator handle.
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
        ExtractIf::new(self, predicate)
    }

    /// Removes an entry addressed by a live key pointer obtained from this map.
    ///
    /// # Safety
    /// `key` must point to an initialized key in this map, and no structural mutation may occur
    /// between obtaining the pointer and calling this method.
    pub(crate) unsafe fn remove_entry_by_pointer(&mut self, key: *const K) -> Option<(K, V)>
    where
        K: Ord,
    {
        let result = {
            // SAFETY: The caller guarantees this pointer remains a live key through the search.
            unsafe { TreeSearch::search(self.root_view(), &*key) }
        };
        match result {
            SearchResult::Found { leaf, index, path } => {
                self.editor().remove_entry_at(leaf, index, path)
            }
            SearchResult::Empty | SearchResult::Vacant { .. } => None,
            SearchResult::Corrupt => None,
        }
    }
}

impl<K, V, A: Release> Drop for BPlusTreeMap<K, V, A> {
    fn drop(&mut self) {
        self.clear();
    }
}

impl<K, V, A: Release> IntoIterator for BPlusTreeMap<K, V, A> {
    type Item = (K, V);
    type IntoIter = IntoIter<K, V, A>;

    fn into_iter(self) -> Self::IntoIter {
        self.into()
    }
}

impl<'a, K, V, A: Release> IntoIterator for &'a BPlusTreeMap<K, V, A> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, K, V, A: Release> IntoIterator for &'a mut BPlusTreeMap<K, V, A> {
    type Item = (&'a K, &'a mut V);
    type IntoIter = IterMut<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<K, V, A: Release> Default for BPlusTreeMap<K, V, A>
where
    A: Default,
{
    fn default() -> Self {
        Self::new_in(A::default())
    }
}

#[cfg(feature = "panic-api")]
impl<K: Ord, V, A: Release> Extend<(K, V)> for BPlusTreeMap<K, V, A> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, iter: I) {
        let mut input = iter.into_iter();
        if let Err(error) = self.try_extend(&mut input) {
            drop(error);
            panic!("B+ tree map extension failed to allocate a node");
        }
    }
}

#[cfg(feature = "panic-api")]
impl<K, V, A: Release> FromIterator<(K, V)> for BPlusTreeMap<K, V, A>
where
    K: Ord,
    A: Default,
{
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        match Self::try_from_iter(iter) {
            Ok(map) => map,
            Err(error) => {
                drop(error);
                panic!("B+ tree map construction failed to allocate a node");
            }
        }
    }
}

impl<K, V, A: Release> fmt::Debug for BPlusTreeMap<K, V, A>
where
    K: fmt::Debug,
    V: fmt::Debug,
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_map().entries(self.iter()).finish()
    }
}

impl<K, V, A: Release, B: Release> PartialEq<BPlusTreeMap<K, V, B>> for BPlusTreeMap<K, V, A>
where
    K: PartialEq,
    V: PartialEq,
{
    fn eq(&self, other: &BPlusTreeMap<K, V, B>) -> bool {
        self.len == other.len && self.iter().eq(other.iter())
    }
}

impl<K, V, A: Release> Eq for BPlusTreeMap<K, V, A>
where
    K: Eq,
    V: Eq,
{
}

impl<K, V, A: Release, B: Release> PartialOrd<BPlusTreeMap<K, V, B>> for BPlusTreeMap<K, V, A>
where
    K: PartialOrd,
    V: PartialOrd,
{
    fn partial_cmp(&self, other: &BPlusTreeMap<K, V, B>) -> Option<Ordering> {
        self.iter().partial_cmp(other.iter())
    }
}

impl<K, V, A: Release> Ord for BPlusTreeMap<K, V, A>
where
    K: Ord,
    V: Ord,
{
    fn cmp(&self, other: &Self) -> Ordering {
        self.iter().cmp(other.iter())
    }
}

impl<K, V, A: Release> Hash for BPlusTreeMap<K, V, A>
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
impl<K, V, A: Release, Q: Ord + ?Sized> Index<&Q> for BPlusTreeMap<K, V, A>
where
    K: Borrow<Q> + Ord,
{
    type Output = V;

    fn index(&self, key: &Q) -> &Self::Output {
        self.get(key).expect("no entry found for key")
    }
}

// SAFETY: The map uniquely owns every node and payload; moving its allocator handle preserves
// the allocation domain, and Send payloads may be exclusively accessed on the new thread.
unsafe impl<K: Send, V: Send, A: Release + Send> Send for BPlusTreeMap<K, V, A> {}

// SAFETY: Shared map access reads initialized keys and values; Sync bounds preserve those reads.
unsafe impl<K: Sync, V: Sync, A: Release + Sync> Sync for BPlusTreeMap<K, V, A> {}

#[cfg(test)]
mod tests {
    use std::{
        cmp::Ordering,
        collections::BTreeMap as OracleMap,
        mem::size_of,
        num::NonZeroUsize,
        ptr::{eq, from_ref},
        sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
        vec::Vec,
    };

    use allocx_core::{Release, ReserveError};
    use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

    use crate::{
        map::BPlusTreeMap,
        node::{
            LeafPtr, MAX_INTERNAL_CHILDREN, MAX_LEAF_ENTRIES, MIN_INTERNAL_CHILDREN,
            MIN_LEAF_ENTRIES, NodePtr,
        },
        set::BPlusTreeSet,
    };

    #[cfg(feature = "diagnostics")]
    use crate::BPlusDiagnostics;

    static KEY_COMPARISONS: AtomicUsize = AtomicUsize::new(0);

    #[derive(Eq, PartialEq)]
    struct CountedKey(i32);

    impl Ord for CountedKey {
        fn cmp(&self, other: &Self) -> Ordering {
            let slot_reads = LeafPtr::<Self, ()>::payload_slot_reads();
            KEY_COMPARISONS.fetch_add(1, AtomicOrdering::Relaxed);
            let ordering = self.0.cmp(&other.0);
            assert_eq!(
                LeafPtr::<Self, ()>::payload_slot_reads(),
                slot_reads,
                "key comparisons must not read the payload-slot directory"
            );
            ordering
        }
    }

    impl PartialOrd for CountedKey {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    struct NodeSummary<K, V> {
        first: LeafPtr<K, V>,
        last: LeafPtr<K, V>,
        entries: usize,
        leaf_depth: usize,
    }

    fn allocator() -> ModelAllocator {
        match ModelAllocator::new(ModelConfig {
            region_bytes: 4_000_000,
            max_alignment: 64,
            max_metadata_records: 1_024,
        }) {
            Ok(allocator) => allocator,
            Err(error) => panic!("model allocator setup failed: {error}"),
        }
    }

    fn verify_node<K: Ord, V>(
        node: NodePtr<K, V>,
        is_root: bool,
        depth: usize,
        visited: &mut Vec<NodePtr<K, V>>,
        leaves: &mut Vec<LeafPtr<K, V>>,
    ) -> Option<NodeSummary<K, V>> {
        if visited.iter().any(|seen| seen.ptr_eq(node)) {
            return None;
        }
        visited.push(node);

        if let Some(leaf) = node.leaf() {
            let len = leaf.len();
            if !leaf.payload_slots_are_valid()
                || len > MAX_LEAF_ENTRIES
                || (is_root && len == 0)
                || (!is_root && len < MIN_LEAF_ENTRIES)
            {
                return None;
            }
            let mut index = 1;
            while index < len {
                // SAFETY: Both keys lie within the leaf's initialized prefix.
                let ordering =
                    unsafe { (&*leaf.key_pointer(index - 1)).cmp(&*leaf.key_pointer(index)) };
                if ordering != Ordering::Less {
                    return None;
                }
                index += 1;
            }
            leaves.push(leaf);
            return Some(NodeSummary {
                first: leaf,
                last: leaf,
                entries: len,
                leaf_depth: depth,
            });
        }

        let internal = node.internal()?;
        let len = internal.len();
        if len + 1 > MAX_INTERNAL_CHILDREN
            || (is_root && len == 0)
            || (!is_root && len + 1 < MIN_INTERNAL_CHILDREN)
        {
            return None;
        }
        let child_count = len + 1;
        let mut first: Option<LeafPtr<K, V>> = None;
        let mut previous: Option<NodeSummary<K, V>> = None;
        let mut total = 0_usize;
        let mut leaf_depth: Option<usize> = None;
        let mut child_index = 0;
        while child_index < child_count {
            let child = internal.child(child_index)?;
            let child_summary = verify_node(child, false, depth + 1, visited, leaves)?;
            if let Some(expected_depth) = leaf_depth {
                if expected_depth != child_summary.leaf_depth {
                    return None;
                }
            } else {
                leaf_depth = Some(child_summary.leaf_depth);
            }
            if child_index > 0 {
                let boundary = internal.boundary(child_index - 1)?;
                if boundary.key_pointer() != child_summary.first.key_pointer(0) {
                    return None;
                }
                let previous_summary = previous?;
                // SAFETY: Each subtree has a non-empty, initialized edge leaf.
                let ordering = unsafe {
                    (&*previous_summary
                        .last
                        .key_pointer(previous_summary.last.len() - 1))
                        .cmp(&*child_summary.first.key_pointer(0))
                };
                if ordering != Ordering::Less {
                    return None;
                }
            } else {
                first = Some(child_summary.first);
            }
            total = total.checked_add(child_summary.entries)?;
            previous = Some(child_summary);
            child_index += 1;
        }
        Some(NodeSummary {
            first: first?,
            last: previous?.last,
            entries: total,
            leaf_depth: leaf_depth?,
        })
    }

    fn verify_map<K: Ord, V, A: Release>(map: &BPlusTreeMap<K, V, A>) {
        let mut visited = Vec::new();
        let mut leaves = Vec::new();
        let Some(root) = map.root_view() else {
            assert_eq!(map.len, 0);
            assert_eq!(map.height, 0);
            assert!(leaves.is_empty());
            return;
        };
        let summary = match verify_node(root, true, 0, &mut visited, &mut leaves) {
            Some(summary) => summary,
            None => panic!("B+ tree node invariants failed"),
        };
        assert_eq!(summary.entries, map.len);
        assert_eq!(summary.leaf_depth, map.height);
        assert!(same_leaf(summary.first.previous(), None));
        assert!(same_leaf(summary.last.next(), None));
        for (index, leaf) in leaves.iter().copied().enumerate() {
            let expected_previous = index
                .checked_sub(1)
                .and_then(|prior| leaves.get(prior).copied());
            let expected_next = leaves.get(index + 1).copied();
            assert!(same_leaf(leaf.previous(), expected_previous));
            assert!(same_leaf(leaf.next(), expected_next));
        }
    }

    fn same_leaf<K, V>(left: Option<LeafPtr<K, V>>, right: Option<LeafPtr<K, V>>) -> bool {
        match (left, right) {
            (None, None) => true,
            (Some(left), Some(right)) => left.ptr_eq(right),
            _ => false,
        }
    }

    #[test]
    fn keyed_removal_reuses_parent_and_grandparent_separator_slots_until_underflow() {
        let mut map = BPlusTreeMap::new_in(allocator());
        let mut set = BPlusTreeSet::new_in(allocator());
        let mut oracle = OracleMap::new();
        // Ascending splits leave two minimum-sized internal nodes. Give their target
        // leaves one spare key each, and the next sibling two spare keys to lend from.
        let stride = 4 * MIN_LEAF_ENTRIES;
        let ancestor_min = stride * MIN_INTERNAL_CHILDREN;
        let sibling_min = ancestor_min + stride;
        let extras = [
            stride + 1,
            ancestor_min + 1,
            sibling_min + 1,
            sibling_min + 2,
        ];
        for key in (0..=MIN_LEAF_ENTRIES * (MAX_INTERNAL_CHILDREN + 1))
            .map(|i| 4 * i)
            .chain(extras)
        {
            assert!(map.try_insert(key, key * 7).is_ok());
            assert!(set.try_insert(key).is_ok());
            oracle.insert(key, key * 7);
        }
        assert_eq!(map.height, 2);
        let root = map.root_view().and_then(NodePtr::internal).expect("root");
        let left = root
            .child(0)
            .and_then(NodePtr::internal)
            .expect("left child");
        for (owner, first) in [(left, stride), (root, ancestor_min)] {
            let slot = owner.boundary(0).expect("separator").key_pointer();
            assert_eq!(
                map.get_key_value(&first).map(|(k, _)| from_ref(k)),
                Some(slot)
            );
            assert_eq!(map.remove_entry(&first), oracle.remove_entry(&first));
            assert_eq!(set.take(&first), Some(first));
            assert!(!map.contains_key(&first));
            assert!(!set.contains(&first));
            let next = first + 1;
            assert_eq!(
                map.get_key_value(&next).map(|(k, _)| from_ref(k)),
                Some(slot)
            );
            assert!(set.contains(&next));
            verify_map(&map);
        }

        // Removing the minimum again must borrow from the right; one more removal
        // merges the siblings and collapses the root. Both still need the full path.
        for (first, height) in [(ancestor_min + 1, 2), (ancestor_min + 4, 1)] {
            assert_eq!(map.remove(&first), oracle.remove(&first));
            assert!(set.remove(&first));
            assert_eq!(map.height, height);
            verify_map(&map);
            assert!(map.iter().eq(oracle.iter()));
            assert!(set.iter().eq(oracle.keys()));
        }
    }

    #[test]
    fn structural_invariants_hold_through_splits_borrows_merges_and_root_collapse() {
        let mut map = BPlusTreeMap::new_in(allocator());
        let mut oracle = OracleMap::new();
        let mut keys: Vec<i32> = (0..2_048).collect();
        let mut state = 0x84c1_6a2d_5b7e_390f_u64;
        for index in (1..keys.len()).rev() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            keys.swap(index, state as usize % (index + 1));
        }
        for key in keys.iter().copied() {
            assert!(map.try_insert(key, key.wrapping_mul(7)).is_ok());
            oracle.insert(key, key.wrapping_mul(7));
            verify_map(&map);
        }
        for key in keys {
            assert_eq!(map.remove_entry(&key), oracle.remove_entry(&key));
            verify_map(&map);
        }
        assert!(map.is_empty());
        verify_map(&map);
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn diagnostics_report_nodes_mutations_comparisons_and_occupancy() {
        BPlusDiagnostics::reset();
        let mut map = BPlusTreeMap::new_in(allocator());
        for key in 0..5_000 {
            assert!(map.try_insert(key, key).is_ok());
        }
        for key in (0..5_000).step_by(3) {
            assert!(map.remove(&key).is_some());
        }
        let structure = map.diagnostic_structure();
        let counts = BPlusDiagnostics::snapshot();
        assert_eq!(structure.entries, map.len());
        assert_eq!(
            structure.node_count,
            structure.leaf_count + structure.internal_count
        );
        assert_eq!(structure.entries, 3_333);
        assert!(structure.leaf_count > 1);
        assert!(structure.min_leaf_entries >= MIN_LEAF_ENTRIES);
        assert!(structure.max_leaf_entries <= MAX_LEAF_ENTRIES);
        assert!(structure.min_internal_children >= 2);
        assert!(structure.internal_child_count >= structure.internal_count * 2);
        assert!(structure.internal_child_capacity >= structure.internal_count);
        assert!(counts.node_allocations >= structure.node_count);
        assert!(counts.node_releases > 0);
        assert!(counts.leaf_splits > 0);
        assert!(counts.internal_splits > 0);
        assert!(counts.borrows + counts.merges > 0);
        assert!(counts.comparisons > 0);
    }

    #[test]
    fn leaf_slot_directory_survives_split_redistribution_and_merge() {
        let mut map = BPlusTreeMap::new_in(allocator());
        let mut oracle = OracleMap::new();
        for index in 0..MAX_LEAF_ENTRIES {
            let key = index as i32 * 10;
            assert!(map.try_insert(key, key * 7).is_ok());
            oracle.insert(key, key * 7);
        }
        for _ in 0..MIN_LEAF_ENTRIES {
            assert_eq!(map.pop_first(), oracle.pop_first());
        }
        for index in MAX_LEAF_ENTRIES..MAX_LEAF_ENTRIES + MIN_LEAF_ENTRIES {
            let key = index as i32 * 10;
            assert!(map.try_insert(key, key * 7).is_ok());
            oracle.insert(key, key * 7);
        }
        let Some(full_leaf) = map.root_view().and_then(NodePtr::leaf) else {
            panic!("the full tree must still be a leaf");
        };
        assert_eq!(full_leaf.len(), MAX_LEAF_ENTRIES);
        assert!(full_leaf.payload_slots_are_valid());
        let split_key = (MAX_LEAF_ENTRIES + MIN_LEAF_ENTRIES) as i32 * 10;
        assert!(map.try_insert(split_key, split_key * 7).is_ok());
        oracle.insert(split_key, split_key * 7);
        verify_map(&map);
        assert_eq!(map.pop_first(), oracle.pop_first());
        assert_eq!(map.pop_first(), oracle.pop_first());
        verify_map(&map);
        let Some(root) = map.root_view() else {
            panic!("the merged entries must remain in the map");
        };
        let Some(merged_leaf) = root.leaf() else {
            panic!("merging the root's children must collapse the root");
        };
        assert_eq!(merged_leaf.len(), MAX_LEAF_ENTRIES - 1);
        assert_eq!(
            map.iter()
                .map(|(key, value)| (*key, *value))
                .collect::<Vec<_>>(),
            oracle.into_iter().collect::<Vec<_>>()
        );
        verify_map(&map);
    }

    #[test]
    fn sorted_key_storage_is_contiguous_and_search_skips_payload_slots() {
        let mut map = BPlusTreeMap::new_in(allocator());
        let mut set = BPlusTreeSet::new_in(allocator());
        for key in 0..192 {
            assert!(map.try_insert(key, key * 7).is_ok());
            assert!(set.try_insert(key).is_ok());
        }

        let leaves = map.iter().map(|(key, _)| *key).collect::<Vec<_>>();
        assert_eq!(leaves, (0..192).collect::<Vec<_>>());
        for leaf in map_leaf_pointers(&map) {
            let base = leaf.key_pointer(0) as usize;
            for index in 1..leaf.len() {
                assert_eq!(
                    leaf.key_pointer(index) as usize,
                    base + index * size_of::<i32>()
                );
            }
        }

        LeafPtr::<i32, i32>::reset_payload_slot_reads();
        assert_eq!(map.get(&97), Some(&679));
        assert_eq!(LeafPtr::<i32, i32>::payload_slot_reads(), 1);

        LeafPtr::<i32, i32>::reset_payload_slot_reads();
        assert!(map.contains_key(&97));
        assert_eq!(LeafPtr::<i32, i32>::payload_slot_reads(), 0);

        LeafPtr::<i32, i32>::reset_payload_slot_reads();
        assert_eq!(map.get(&1_000), None);
        assert_eq!(LeafPtr::<i32, i32>::payload_slot_reads(), 0);

        LeafPtr::<i32, i32>::reset_payload_slot_reads();
        assert!(!map.contains_key(&1_000));
        assert_eq!(LeafPtr::<i32, i32>::payload_slot_reads(), 0);

        LeafPtr::<i32, ()>::reset_payload_slot_reads();
        assert!(set.contains(&97));
        assert_eq!(LeafPtr::<i32, ()>::payload_slot_reads(), 0);
        LeafPtr::<i32, ()>::reset_payload_slot_reads();
        assert!(!set.contains(&1_000));
        assert_eq!(LeafPtr::<i32, ()>::payload_slot_reads(), 0);
    }

    #[test]
    fn key_comparisons_do_not_read_payload_slots_and_map_misses_skip_them() {
        let mut map = BPlusTreeMap::new_in(allocator());
        for key in 0..192 {
            assert!(map.try_insert(CountedKey(key), key * 7).is_ok());
        }

        LeafPtr::<CountedKey, i32>::reset_payload_slot_reads();
        assert_eq!(map.get(&CountedKey(97)), Some(&679));
        assert_eq!(
            LeafPtr::<CountedKey, i32>::payload_slot_reads(),
            1,
            "a map hit reads one payload slot after searching"
        );

        LeafPtr::<CountedKey, i32>::reset_payload_slot_reads();
        assert_eq!(map.get(&CountedKey(1_000)), None);
        assert_eq!(LeafPtr::<CountedKey, i32>::payload_slot_reads(), 0);
    }

    fn map_leaf_pointers<K, V, A: Release>(map: &BPlusTreeMap<K, V, A>) -> Vec<LeafPtr<K, V>> {
        let mut leaves = Vec::new();
        let Some(mut cursor) = map.root_view() else {
            return leaves;
        };
        while let Some(internal) = cursor.internal() {
            let Some(child) = internal.child(0) else {
                return leaves;
            };
            cursor = child;
        }
        let Some(mut leaf) = cursor.leaf() else {
            return leaves;
        };
        loop {
            leaves.push(leaf);
            let Some(next) = leaf.next() else {
                break;
            };
            leaf = next;
        }
        leaves
    }

    #[test]
    fn edge_path_search_short_circuits_outside_lookup_misses() {
        let test_allocator = match ModelAllocator::new(ModelConfig {
            region_bytes: 4_000_000,
            max_alignment: 64,
            max_metadata_records: 2_048,
        }) {
            Ok(allocator) => allocator,
            Err(error) => panic!("model allocator setup failed: {error}"),
        };
        let mut map = BPlusTreeMap::new_in(test_allocator);
        for value in (0..4_098).step_by(2) {
            assert!(map.try_insert(CountedKey(value), value).is_ok());
        }
        assert!(map.height > 1);

        KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
        assert!(map.get(&CountedKey(-1)).is_none());
        let before_minimum = KEY_COMPARISONS.load(AtomicOrdering::Relaxed);
        KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
        assert!(map.get(&CountedKey(1)).is_none());
        let within_first_leaf = KEY_COMPARISONS.load(AtomicOrdering::Relaxed);
        assert!(before_minimum < within_first_leaf);

        KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
        assert!(map.get(&CountedKey(4_097)).is_none());
        let after_maximum = KEY_COMPARISONS.load(AtomicOrdering::Relaxed);
        KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
        assert!(map.get(&CountedKey(4_095)).is_none());
        let within_last_leaf = KEY_COMPARISONS.load(AtomicOrdering::Relaxed);
        assert!(after_maximum < within_last_leaf);

        assert!(map.try_insert(CountedKey(4_097), 4_097).is_ok());
        assert!(map.get(&CountedKey(4_097)).is_some());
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
            let Ok(mut map) = BPlusTreeMap::try_from_sorted_slots_in(&mut slots, allocator())
            else {
                panic!("valid sorted slots");
            };
            assert!(slots.iter().all(Option::is_none));
            verify_map(&map);
            let mut width = len.div_ceil(64);
            let mut height = 0;
            while width > 1 {
                height += 1;
                width = width.div_ceil(63);
            }
            assert_eq!(map.height, height);
            assert!(
                map.iter()
                    .map(|(&k, &v)| (k, v))
                    .eq((0..len).map(|i| (2 * i, i)))
            );
            assert!(map.try_insert(1, 100).is_ok());
            verify_map(&map);
            assert_eq!(map.remove(&1), Some(100));
            verify_map(&map);
            let mut remaining = len;
            while remaining != 0 {
                remaining -= 1;
                assert_eq!(map.pop_last(), Some((2 * remaining, remaining)));
            }
            verify_map(&map);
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
                let Ok(mut map) = BPlusTreeMap::try_from_sorted_slots_in(&mut slots, &left) else {
                    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
                    continue;
                };
                let mut slots: Vec<_> = (0..n).map(|i| Some((i * 3, -i))).collect();
                let Ok(mut other) = BPlusTreeMap::try_from_sorted_slots_in(&mut slots, &b) else {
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
                            verify_map(&tail);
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
                verify_map(&map);
                verify_map(&other);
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
        let mut map = BPlusTreeMap::new_in(&a);
        for i in 0..n {
            let k = (i * 31 % n) * 2;
            map.try_insert(k, k).expect("shuffled insert");
        }
        for pivot in [-1, 1, n, 2 * n - 2, 2 * n] {
            let Ok(mut tail) = map.try_split_off_in(&pivot, &b) else {
                panic!("split")
            };
            verify_map(&map);
            verify_map(&tail);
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
            verify_map(&map);
            verify_map(&tail);
            assert_eq!(map.len(), n as usize);
            assert_eq!(b.inspect_stats().live_blocks(), Some(0));
            for i in 0..n {
                assert!(map.contains_key(&(2 * i)));
            }
        }
    }
}
