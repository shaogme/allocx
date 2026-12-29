use core::{
    borrow::Borrow,
    cmp::Ordering,
    iter::FusedIterator,
    marker::PhantomData,
    mem::MaybeUninit,
    ops::{Bound, RangeBounds},
};

use allocx_core::Release;

use crate::{
    backend::Detached,
    classic::{
        node::{Geometry, NodeEdge, NodePtr},
        storage::TreeStorage,
    },
    map::RangeError,
};

struct EntryPointer<K, V> {
    node: NodePtr<K, V>,
    index: usize,
}

// Each bound selects a gap between keys, including on internal nodes:
// equality does not end the descent because a separator is itself an item.
struct Endpoint<'a, Q: ?Sized> {
    query: &'a Q,
    upper: bool,
}

impl<'a, Q: Ord + ?Sized> Endpoint<'a, Q> {
    fn new<const BACK: bool>(bound: Bound<&'a Q>) -> Option<Self> {
        let (query, upper) = match bound {
            Bound::Included(query) => (query, BACK),
            Bound::Excluded(query) => (query, !BACK),
            Bound::Unbounded => return None,
        };
        Some(Self { query, upper })
    }

    fn partition<K: Borrow<Q>, V>(&self, node: NodePtr<K, V>) -> usize {
        let mut low = 0;
        let mut high = node.len();
        while low < high {
            let middle = low + (high - low) / 2;
            // SAFETY: middle is within the initialized prefix. Both
            // endpoints are located before any values can be yielded.
            let key = unsafe { &*node.key(middle) };
            let order = key.borrow().cmp(self.query);
            if order == Ordering::Less || (self.upper && order == Ordering::Equal) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }
}

// Node headers already require every key count to fit in a byte. The
// rightmost child index equals that count. Store indices separately so
// every frame does not acquire a word of padding on 64-bit machines.
const _: () = assert!(Geometry::max_keys() <= u8::MAX as usize);

// Only internal nodes need a frame. Each frame records the edge leading
// to the active leaf; its two adjacent separators still belong to the
// parent. A leaf run is a *logical* half-open slot interval, not a slice:
// values from earlier calls may still be exclusively borrowed, even for ZSTs.
struct Cursor<K, V> {
    parents: [MaybeUninit<NodePtr<K, V>>; Geometry::max_height()],
    edges: [u8; Geometry::max_height()],
    depth: usize,
    leaf: Option<NodePtr<K, V>>,
    lo: usize,
    hi: usize,
}

impl<K, V> Copy for Cursor<K, V> {}

impl<K, V> Clone for Cursor<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K, V> Cursor<K, V> {
    fn empty() -> Self {
        Self {
            parents: [MaybeUninit::uninit(); Geometry::max_height()],
            edges: [0; Geometry::max_height()],
            depth: 0,
            leaf: None,
            lo: 0,
            hi: 0,
        }
    }

    fn edge<const BACK: bool>(root: Option<NodePtr<K, V>>) -> Self {
        let mut cursor = Self::empty();
        if let Some(node) = root {
            cursor.descend::<BACK>(node);
        }
        cursor
    }

    fn push(&mut self, node: NodePtr<K, V>, child: usize) {
        // Every pushed edge decreases the remaining height. Even the
        // sparsest tree representable by usize has at most MAX_HEIGHT edges.
        self.parents[self.depth].write(node);
        self.edges[self.depth] = child as u8;
        self.depth += 1;
    }

    fn descend<const BACK: bool>(&mut self, mut node: NodePtr<K, V>) {
        while !node.is_leaf() {
            let index = if BACK { node.len() } else { 0 };
            self.push(node, index);
            node = node
                .child(index)
                .expect("internal node has an extreme child");
        }
        self.leaf = Some(node);
        self.lo = 0;
        self.hi = node.len();
    }

    fn parent(&self, level: usize) -> NodePtr<K, V> {
        debug_assert!(level < self.depth);
        // SAFETY: push initialized all parent pointers below depth.
        unsafe { self.parents[level].assume_init() }
    }

    fn root(&self) -> Option<NodePtr<K, V>> {
        if self.depth == 0 {
            return self.leaf;
        }
        Some(self.parent(0))
    }

    // Called only when the leaf run is exhausted or skipped. Move to
    // the adjacent leaf and return the unique real K/V between the two.
    fn separator<const BACK: bool>(&mut self) -> Option<EntryPointer<K, V>> {
        while self.depth != 0 {
            let level = self.depth - 1;
            let node = self.parent(level);
            let edge = self.edges[level] as usize;
            let at_edge = if BACK { edge == 0 } else { edge == node.len() };
            if at_edge {
                self.depth -= 1;
                continue;
            }
            let (index, next) = if BACK {
                (edge - 1, edge - 1)
            } else {
                (edge, edge + 1)
            };
            self.edges[level] = next as u8;
            let child = node.child(next)?;
            self.descend::<BACK>(child);
            return Some(EntryPointer { node, index });
        }
        None
    }

    #[inline]
    fn available(&self) -> usize {
        self.hi - self.lo
    }

    #[inline]
    fn take_slot<const BACK: bool>(&mut self, skip: usize) -> Option<EntryPointer<K, V>> {
        debug_assert!(skip < self.available());
        let index = if BACK {
            self.hi -= skip + 1;
            self.hi
        } else {
            let index = self.lo + skip;
            self.lo = index + 1;
            index
        };
        Some(EntryPointer {
            node: self.leaf?,
            index,
        })
    }

    // Whole-map iterators know the exact remaining count, so crossing a
    // leaf never needs to inspect the opposite cursor.
    #[inline]
    fn nth<const BACK: bool>(&mut self, mut skip: usize) -> Option<EntryPointer<K, V>> {
        loop {
            let available = self.available();
            if skip < available {
                return self.take_slot::<BACK>(skip);
            }
            let separator = self.separator::<BACK>()?;
            skip -= available;
            if skip == 0 {
                return Some(separator);
            }
            skip -= 1;
        }
    }

    fn seek<const BACK: bool, Q>(
        &mut self,
        mut node: NodePtr<K, V>,
        bound: Option<&Endpoint<'_, Q>>,
    ) where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let Some(bound) = bound else {
            self.descend::<BACK>(node);
            return;
        };
        loop {
            let slot = bound.partition(node);
            if node.is_leaf() {
                self.leaf = Some(node);
                self.lo = if BACK { 0 } else { slot };
                self.hi = if BACK { slot } else { node.len() };
                return;
            }
            self.push(node, slot);
            node = node.child(slot).expect("internal node has all child edges");
        }
    }

    // Adjacent leaves share precisely one separator. Above their common
    // ancestor the paths agree; below it each follows the inward extreme.
    fn adjacent(&self, other: &Self) -> bool {
        for level in (0..self.depth.min(other.depth)).rev() {
            let parent = self.parent(level);
            let left = self.edges[level] as usize;
            let right = other.edges[level] as usize;
            if parent.ptr_eq(other.parent(level)) {
                return left + 1 == right;
            }
            if left != parent.len() || right != 0 {
                return false;
            }
        }
        false
    }
}

// A detached tree has no public iterators. Its raw forward cursor can
// therefore move each initialized pair once without balancing or comparing.
// Traversal uses headers and owning edges only, never consumed key bytes.
pub struct Evacuation<'a, K, V, A: Release> {
    allocator: &'a A,
    root: Option<NodeEdge<K, V>>,
    cursor: Cursor<K, V>,
    remaining: usize,
}

impl<'a, K, V, A: Release> Evacuation<'a, K, V, A> {
    pub(crate) fn detach(allocator: &'a A, root: &mut Option<NodeEdge<K, V>>, len: usize) -> Self {
        let root = root.take();
        Self {
            allocator,
            cursor: Cursor::edge::<false>(root.as_ref().map(NodeEdge::view)),
            root,
            remaining: len,
        }
    }

    pub(crate) fn take(&mut self) -> Option<(K, V)> {
        self.remaining = self.remaining.checked_sub(1)?;
        let slot = self.cursor.nth::<false>(0)?;
        Some((
            slot.node.take_key(slot.index),
            slot.node.take_value(slot.index),
        ))
    }
}

impl<K, V, A: Release> Drop for Evacuation<'_, K, V, A> {
    fn drop(&mut self) {
        if let Some(root) = self.root.take() {
            TreeStorage::release_shells(self.allocator, root);
        }
    }
}

/// A double-ended iterator over a map's pairs in key order.
pub struct Iter<'a, K, V> {
    front: Cursor<K, V>,
    back: Option<Cursor<K, V>>,
    remaining: usize,
    marker: PhantomData<&'a (K, V)>,
}

impl<'a, K, V> Iter<'a, K, V> {
    pub(crate) fn new(root: Option<NodePtr<K, V>>, len: usize) -> Self {
        Self {
            front: Cursor::edge::<false>(root),
            back: None,
            remaining: len,
            marker: PhantomData,
        }
    }

    fn item(pointer: EntryPointer<K, V>) -> (&'a K, &'a V) {
        // SAFETY: The iterator borrows the map immutably for 'a; cursor entries are initialized.
        unsafe {
            (
                &*pointer.node.key(pointer.index),
                &*pointer.node.value(pointer.index),
            )
        }
    }
}

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.nth(0)
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        if n >= self.remaining {
            self.remaining = 0;
            return None;
        }
        self.remaining -= n + 1;
        self.front.nth::<false>(n).map(Self::item)
    }

    fn fold<B, F>(mut self, mut acc: B, mut f: F) -> B
    where
        F: FnMut(B, Self::Item) -> B,
    {
        while self.remaining != 0 {
            // The back cursor may already have consumed part of this leaf.
            // Clip the entire run once, rather than checking each slot.
            let node = self.front.leaf.expect("nonempty iterator has a leaf");
            let run = self.front.available().min(self.remaining);
            for index in self.front.lo..self.front.lo + run {
                acc = f(acc, Self::item(EntryPointer { node, index }));
            }
            self.remaining -= run;
            if self.remaining == 0 {
                break;
            }
            // A real internal pair separates consecutive runs. Moving to
            // the next leaf replaces both slot bounds of the exhausted run.
            let pair = self.front.separator::<false>().expect("next separator");
            acc = f(acc, Self::item(pair));
            self.remaining -= 1;
        }
        acc
    }

    fn count(self) -> usize {
        self.remaining
    }

    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K, V> DoubleEndedIterator for Iter<'_, K, V> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.nth_back(0)
    }

    #[inline]
    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        if n >= self.remaining {
            self.remaining = 0;
            return None;
        }
        self.remaining -= n + 1;
        let back = self
            .back
            .get_or_insert_with(|| Cursor::edge::<true>(self.front.root()));
        back.nth::<true>(n).map(Self::item)
    }
}

impl<K, V> ExactSizeIterator for Iter<'_, K, V> {}

impl<K, V> FusedIterator for Iter<'_, K, V> {}

/// A double-ended iterator over a map's keys and mutable values in key order.
pub struct IterMut<'a, K, V> {
    front: Cursor<K, V>,
    back: Option<Cursor<K, V>>,
    remaining: usize,
    marker: PhantomData<&'a mut (K, V)>,
}

impl<'a, K, V> IterMut<'a, K, V> {
    pub(crate) fn new(root: Option<NodePtr<K, V>>, len: usize) -> Self {
        Self {
            front: Cursor::edge::<false>(root),
            back: None,
            remaining: len,
            marker: PhantomData,
        }
    }

    fn item(pointer: EntryPointer<K, V>) -> (&'a K, &'a mut V) {
        // SAFETY: The exclusive map borrow and remaining count ensure each key/value slot is
        // yielded once; key and value arrays are disjoint fields in every node.
        unsafe {
            (
                &*pointer.node.key(pointer.index),
                &mut *pointer.node.value_pointer(pointer.index),
            )
        }
    }
}

impl<'a, K, V> Iterator for IterMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.nth(0)
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        if n >= self.remaining {
            self.remaining = 0;
            return None;
        }
        self.remaining -= n + 1;
        self.front.nth::<false>(n).map(Self::item)
    }

    fn count(self) -> usize {
        self.remaining
    }

    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K, V> DoubleEndedIterator for IterMut<'_, K, V> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.nth_back(0)
    }

    #[inline]
    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        if n >= self.remaining {
            self.remaining = 0;
            return None;
        }
        self.remaining -= n + 1;
        let back = self
            .back
            .get_or_insert_with(|| Cursor::edge::<true>(self.front.root()));
        back.nth::<true>(n).map(Self::item)
    }
}

impl<K, V> ExactSizeIterator for IterMut<'_, K, V> {}

impl<K, V> FusedIterator for IterMut<'_, K, V> {}

impl<K, V> Clone for Iter<'_, K, V> {
    fn clone(&self) -> Self {
        Self {
            front: self.front,
            back: self.back,
            remaining: self.remaining,
            marker: PhantomData,
        }
    }
}

struct RangeState<K, V> {
    front: Cursor<K, V>,
    back: Cursor<K, V>,
    // Once the cursors meet, only front owns the residual leaf interval.
    joined: bool,
}

impl<K, V> RangeState<K, V> {
    fn new<Q, R>(root: Option<NodePtr<K, V>>, bounds: R) -> Result<Self, RangeError>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
        R: RangeBounds<Q>,
    {
        let start = Endpoint::new::<false>(bounds.start_bound());
        let end = Endpoint::new::<true>(bounds.end_bound());
        let mut state = Self {
            front: Cursor::empty(),
            back: Cursor::empty(),
            joined: true,
        };
        if let (Some(left), Some(right)) = (&start, &end) {
            match left.query.cmp(right.query) {
                Ordering::Greater => return Err(RangeError::InvalidBounds),
                Ordering::Equal if left.upper && !right.upper => {
                    return Err(RangeError::InvalidBounds);
                }
                _ => {}
            }
            if let Some(node) = root {
                state.seek_both(node, left, right);
            }
        } else if let Some(node) = root {
            state.front.seek::<false, _>(node, start.as_ref());
            state.back.seek::<true, _>(node, end.as_ref());
            state.joined = false;
            state.join_if_same_leaf();
        }
        Ok(state)
    }

    // Separators above the first differing child are outside both ends.
    // Retain the fork itself: [s, s] for an internal key s enters its two
    // adjacent children and must still yield s exactly once.
    fn seek_both<Q>(
        &mut self,
        mut node: NodePtr<K, V>,
        left: &Endpoint<'_, Q>,
        right: &Endpoint<'_, Q>,
    ) where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        loop {
            let i = left.partition(node);
            let j = right.partition(node);
            if i > j {
                // Reversed physical gaps from an inconsistent comparator.
                return;
            }
            if node.is_leaf() {
                self.front.leaf = Some(node);
                self.front.lo = i;
                self.front.hi = j;
                return;
            }
            let child = node.child(i).expect("internal node has all child edges");
            if i == j {
                node = child;
                continue;
            }
            self.front.push(node, i);
            self.back.push(node, j);
            self.front.seek::<false, _>(child, Some(left));
            let other = node.child(j).expect("internal node has all child edges");
            self.back.seek::<true, _>(other, Some(right));
            self.joined = false;
            return;
        }
    }

    #[inline]
    fn join_if_same_leaf(&mut self) {
        if let (Some(left), Some(right)) = (self.front.leaf, self.back.leaf)
            && left.ptr_eq(right)
        {
            self.front.hi = self.back.hi;
            self.joined = true;
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        if self.joined {
            let len = self.front.available();
            return (len, Some(len));
        }
        // Different leaves have at least one separator between them.
        let lower = self.front.available() + self.back.available() + 1;
        (lower, self.front.adjacent(&self.back).then_some(lower))
    }

    #[inline]
    fn nth<const BACK: bool>(&mut self, mut skip: usize) -> Option<EntryPointer<K, V>> {
        loop {
            let active = if BACK && !self.joined {
                &mut self.back
            } else {
                &mut self.front
            };
            let available = active.available();
            if skip < available {
                return active.take_slot::<BACK>(skip);
            }
            if self.joined {
                active.lo = active.hi;
                return None;
            }
            // Distinct leaves imply a separator. Crossing it can only
            // approach the other endpoint, never step over its leaf.
            let separator = active.separator::<BACK>()?;
            self.join_if_same_leaf();
            skip -= available;
            if skip == 0 {
                return Some(separator);
            }
            skip -= 1;
        }
    }
}

/// A shared, double-ended view of the entries selected by a key range.
pub struct Range<'a, K, V> {
    state: RangeState<K, V>,
    marker: PhantomData<&'a (K, V)>,
}

impl<K, V> Clone for Range<'_, K, V> {
    fn clone(&self) -> Self {
        let state = &self.state;
        Self {
            state: RangeState {
                front: state.front,
                back: state.back,
                joined: state.joined,
            },
            marker: PhantomData,
        }
    }
}

/// An exclusive range yielding disjoint values, including those stored in internal nodes.
///
/// Cloning an exclusive cursor would allow yielding the same slot twice:
///
/// ```compile_fail,E0599
/// use allocx_btree::RangeMut;
/// fn duplicate(range: RangeMut<'_, i32, i32>) {
///     let _ = range.clone();
/// }
/// ```
///
/// Structural edits require ending the view and all outstanding value borrows:
///
/// ```compile_fail,E0499
/// use allocx_btree::BTreeMap;
/// use allocx_core::Release;
/// fn edit<A: Release>(map: &mut BTreeMap<i32, i32, A>) {
///     let mut range = map.try_range_mut(..).expect("valid");
///     let item = range.next();
///     map.clear();
///     drop(item);
/// }
/// ```
pub struct RangeMut<'a, K, V> {
    state: RangeState<K, V>,
    marker: PhantomData<&'a mut (K, V)>,
}

impl<'a, K, V> Range<'a, K, V> {
    pub(crate) fn new<Q, R>(root: Option<NodePtr<K, V>>, bounds: R) -> Result<Self, RangeError>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
        R: RangeBounds<Q>,
    {
        Ok(Self {
            state: RangeState::new(root, bounds)?,
            marker: PhantomData,
        })
    }
}

impl<'a, K, V> Iterator for Range<'a, K, V> {
    type Item = (&'a K, &'a V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.nth(0)
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.state.nth::<false>(n).map(Iter::item)
    }

    fn count(mut self) -> usize {
        let state = &mut self.state;
        let mut total = 0;
        while !state.joined {
            // Each crossing skips a leaf run and exactly one internal pair,
            // even when the run is empty. Joining clips the final run to
            // the back cursor, which may already have yielded some slots.
            total += state.front.available() + 1;
            state.front.separator::<false>().expect("next separator");
            state.join_if_same_leaf();
        }
        total + state.front.available()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.state.size_hint()
    }

    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }
}

impl<K, V> DoubleEndedIterator for Range<'_, K, V> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.nth_back(0)
    }

    #[inline]
    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.state.nth::<true>(n).map(Iter::item)
    }
}

impl<K, V> FusedIterator for Range<'_, K, V> {}

impl<'a, K, V> RangeMut<'a, K, V> {
    pub(crate) fn new<Q, R>(root: Option<NodePtr<K, V>>, bounds: R) -> Result<Self, RangeError>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
        R: RangeBounds<Q>,
    {
        Ok(Self {
            state: RangeState::new(root, bounds)?,
            marker: PhantomData,
        })
    }
}

impl<'a, K, V> Iterator for RangeMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.nth(0)
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.state.nth::<false>(n).map(IterMut::item)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.state.size_hint()
    }

    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }
}

impl<K, V> DoubleEndedIterator for RangeMut<'_, K, V> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.nth_back(0)
    }

    #[inline]
    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.state.nth::<true>(n).map(IterMut::item)
    }
}

impl<K, V> FusedIterator for RangeMut<'_, K, V> {}

// SAFETY: The shared cursor only reads immutable tree structure and Sync payloads;
// it neither accesses nor owns the allocator.
unsafe impl<K: Sync, V: Sync> Send for Iter<'_, K, V> {}

// SAFETY: Shared iterator access cannot advance either cursor or mutate tree slots.
unsafe impl<K: Sync, V: Sync> Sync for Iter<'_, K, V> {}

// SAFETY: The shared cursor only reads immutable tree structure and Sync payloads;
// it neither accesses nor owns the allocator.
unsafe impl<K: Sync, V: Sync> Send for Range<'_, K, V> {}

// SAFETY: Shared iterator access cannot advance either cursor or mutate tree slots.
unsafe impl<K: Sync, V: Sync> Sync for Range<'_, K, V> {}

// SAFETY: The exclusive tree borrow transfers access to unvisited slots only. Both
// ends exclude delivered slots; traversal reads disjoint headers and edges, never
// previously yielded payloads. No allocator handle is used or transferred.
unsafe impl<K: Send, V: Send> Send for IterMut<'_, K, V> {}

// SAFETY: Shared iterator access cannot advance either cursor or mutate tree slots.
unsafe impl<K: Sync, V: Sync> Sync for IterMut<'_, K, V> {}

// SAFETY: The exclusive tree borrow transfers access to unvisited slots only. Both
// ends exclude delivered slots; traversal reads disjoint headers and edges, never
// previously yielded payloads. No allocator handle is used or transferred.
unsafe impl<K: Send, V: Send> Send for RangeMut<'_, K, V> {}

// SAFETY: Shared iterator access cannot advance either cursor or mutate tree slots.
unsafe impl<K: Sync, V: Sync> Sync for RangeMut<'_, K, V> {}

impl<K, V, A: Release> Detached<K, V> for Evacuation<'_, K, V, A> {
    #[inline]
    fn take(&mut self) -> Option<(K, V)> {
        self.take()
    }
}

#[cfg(test)]
mod tests {
    use allocx_testkit::{ModelAllocator, ModelConfig};

    use crate::{BTreeMap, Classic, backend::Engine};

    #[test]
    fn equal_length_ranges_keep_only_edges_at_and_below_the_fork() {
        let small = cfg!(miri);
        let allocator = ModelAllocator::new(ModelConfig {
            region_bytes: if small { 32_768 } else { 65_536 },
            max_alignment: 64,
            max_metadata_records: if small { 32 } else { 192 },
        })
        .expect("domain");
        let mut map = BTreeMap::<_, _, _, Classic>::with_backend_in(allocator);
        let count = if small { 160 } else { 1100 };
        for i in 0..count {
            map.try_insert(i, i).expect("ascending insertion");
        }
        // Every eighth key is promoted on the ascending split path.
        // Repeated promotions exercise every possible shared prefix.
        let levels = if small { 3 } else { 4 };
        for (depth, mid) in [3, 7, 63, 511].into_iter().take(levels).enumerate() {
            let mut range =
                Classic::range(map.test_state(), mid - 1..=mid + 1).expect("three items");
            assert_eq!(range.state.front.depth, depth);
            assert_eq!(range.state.back.depth, depth);
            assert_eq!(range.state.joined, depth == 0);
            assert_eq!(range.size_hint(), (3, Some(3)));
            assert_eq!(range.next_back(), Some((&(mid + 1), &(mid + 1))));
            let snapshot = range.clone();
            assert_eq!(range.nth(1), Some((&mid, &mid)));
            assert_eq!(range.next_back(), None);
            assert!(snapshot.map(|(k, _)| *k).eq(mid - 1..=mid));
        }
    }
}
