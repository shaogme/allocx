mod auxiliary;

pub use self::auxiliary::{IntoIter, Keys, Values, ValuesMut};

use core::{
    borrow::Borrow,
    cmp::Ordering,
    iter::FusedIterator,
    marker::PhantomData,
    mem::MaybeUninit,
    ops::{Bound, RangeBounds},
};

use crate::{
    map::RangeError,
    node::{MAX_HEIGHT, MAX_KEYS, NodePtr},
};

struct EntryPointer<K, V> {
    node: NodePtr<K, V>,
    index: usize,
}

// Node headers already require every key count to fit in a byte. The
// rightmost child index equals that count. Store indices separately so
// every frame does not acquire a word of padding on 64-bit machines.
const _: () = assert!(MAX_KEYS <= u8::MAX as usize);

// Only internal nodes need a frame. Each frame records the edge leading
// to the active leaf; its two adjacent separators still belong to the
// parent. A leaf run is a *logical* half-open slot interval, not a slice:
// values from earlier calls may still be exclusively borrowed, even for ZSTs.
struct Cursor<K, V> {
    parents: [MaybeUninit<NodePtr<K, V>>; MAX_HEIGHT],
    edges: [u8; MAX_HEIGHT],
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
            parents: [MaybeUninit::uninit(); MAX_HEIGHT],
            edges: [0; MAX_HEIGHT],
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

    fn seek<const BACK: bool, Q>(root: Option<NodePtr<K, V>>, bound: Bound<&Q>) -> Self
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let (query, upper) = match bound {
            Bound::Included(query) => (query, BACK),
            Bound::Excluded(query) => (query, !BACK),
            Bound::Unbounded => return Self::edge::<BACK>(root),
        };
        let mut cursor = Self::empty();
        let Some(mut node) = root else { return cursor };
        loop {
            let keys = node.keys_pointer();
            let mut low = 0;
            let mut high = node.len();
            while low < high {
                let middle = low + (high - low) / 2;
                // SAFETY: middle is within this node's initialized prefix.
                // Both seeks finish before the range can yield any values.
                let key = unsafe { &*keys.wrapping_add(middle) };
                let ordering = key.borrow().cmp(query);
                if ordering == Ordering::Less || (upper && ordering == Ordering::Equal) {
                    low = middle + 1;
                } else {
                    high = middle;
                }
            }
            if node.is_leaf() {
                cursor.leaf = Some(node);
                cursor.lo = if BACK { 0 } else { low };
                cursor.hi = if BACK { low } else { node.len() };
                return cursor;
            }
            cursor.push(node, low);
            node = node.child(low).expect("internal node has all child edges");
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

    // Even an inconsistent Ord cannot cause a mutable range to walk past
    // itself. Compare structural gaps, not keys or payload addresses.
    fn before(&self, other: &Self) -> bool {
        for level in 0..self.depth.min(other.depth) {
            let a = self.edges[level];
            let b = other.edges[level];
            if a != b {
                return a < b;
            }
        }
        self.lo < other.hi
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
        let start = bounds.start_bound();
        let end = bounds.end_bound();
        let start_key = match start {
            Bound::Included(key) | Bound::Excluded(key) => Some(key),
            Bound::Unbounded => None,
        };
        let end_key = match end {
            Bound::Included(key) | Bound::Excluded(key) => Some(key),
            Bound::Unbounded => None,
        };
        if let (Some(start_key), Some(end_key)) = (start_key, end_key) {
            match start_key.cmp(end_key) {
                Ordering::Greater => return Err(RangeError::InvalidBounds),
                Ordering::Equal
                    if matches!(start, Bound::Excluded(_)) && matches!(end, Bound::Excluded(_)) =>
                {
                    return Err(RangeError::InvalidBounds);
                }
                Ordering::Less | Ordering::Equal => {}
            }
        }
        let front = Cursor::seek::<false, _>(root, start);
        let back = Cursor::seek::<true, _>(root, end);
        let mut state = Self {
            front,
            back,
            joined: false,
        };
        if !state.front.before(&state.back) {
            state.front.hi = state.front.lo;
            state.joined = true;
        } else {
            state.join_if_same_leaf();
        }
        Ok(state)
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
