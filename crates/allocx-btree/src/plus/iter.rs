mod cursor;

use self::cursor::{Position, TreeCursor};

use core::{borrow::Borrow, iter::FusedIterator, marker::PhantomData, ops::RangeBounds};

use allocx_core::Release;

use crate::{
    backend::Detached,
    map::RangeError,
    plus::{
        node::{NodeEdge, NodePtr},
        storage::TreeStorage,
    },
};

struct RawIter<K, V> {
    front: Option<Position<K, V>>,
    back: Option<Position<K, V>>,
    remaining: usize,
}

impl<K, V> RawIter<K, V> {
    fn new(root: Option<NodePtr<K, V>>, len: usize) -> Self {
        let front = root
            .and_then(TreeCursor::first_leaf)
            .and_then(|leaf| (len > 0).then_some(Position::new(leaf, 0)));
        let back = root.and_then(TreeCursor::last_leaf).and_then(|leaf| {
            len.checked_sub(1)
                .map(|index| Position::new(leaf, index.min(leaf.len() - 1)))
        });
        Self {
            front,
            back,
            remaining: len,
        }
    }

    fn next(&mut self) -> Option<Position<K, V>> {
        let position = self.front?;
        if self.remaining == 0 {
            return None;
        }
        self.front = TreeCursor::advance(position);
        self.remaining -= 1;
        Some(position)
    }

    fn nth(&mut self, n: usize) -> Option<Position<K, V>> {
        if n >= self.remaining {
            self.front = None;
            self.remaining = 0;
            return None;
        }
        let position = self.front?;
        let back = self.back?;
        self.front = TreeCursor::skip_forward(position, back, n);
        self.remaining -= n;
        self.next()
    }

    fn next_back(&mut self) -> Option<Position<K, V>> {
        let position = self.back?;
        if self.remaining == 0 {
            return None;
        }
        self.back = TreeCursor::retreat(position);
        self.remaining -= 1;
        Some(position)
    }

    fn nth_back(&mut self, n: usize) -> Option<Position<K, V>> {
        if n >= self.remaining {
            self.back = None;
            self.remaining = 0;
            return None;
        }
        let front = self.front?;
        let back = self.back?;
        self.back = TreeCursor::skip_backward(back, front, n);
        self.remaining -= n;
        self.next_back()
    }

    fn count(self) -> usize {
        self.remaining
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K, V> Clone for RawIter<K, V> {
    fn clone(&self) -> Self {
        Self {
            front: self.front,
            back: self.back,
            remaining: self.remaining,
        }
    }
}

// A detached tree has no public iterators. Its raw forward cursor can
// therefore move each initialized pair once without balancing or comparing.
// Traversal uses headers and owning edges only, never consumed key bytes.
pub struct Evacuation<'a, K, V, A: Release> {
    allocator: &'a A,
    root: Option<NodeEdge<K, V>>,
    cursor: RawIter<K, V>,
}

impl<'a, K, V, A: Release> Evacuation<'a, K, V, A> {
    pub(crate) fn detach(allocator: &'a A, root: &mut Option<NodeEdge<K, V>>, len: usize) -> Self {
        let root = root.take();
        Self {
            allocator,
            cursor: RawIter::new(root.as_ref().map(NodeEdge::view), len),
            root,
        }
    }

    pub(crate) fn take(&mut self) -> Option<(K, V)> {
        let slot = self.cursor.next()?;
        let leaf = slot.leaf();
        let i = slot.index();
        // SAFETY: Advancing the bounded cursor retires the logical slot.
        // The detached leaf still owns both its dense key and numbered
        // payload, and no other slot maps to the same live payload.
        unsafe { Some((leaf.key_pointer(i).read(), leaf.value_pointer(i).read())) }
    }
}

impl<K, V, A: Release> Drop for Evacuation<'_, K, V, A> {
    fn drop(&mut self) {
        if let Some(root) = self.root.take() {
            TreeStorage::release_shells(self.allocator, root);
        }
    }
}

/// A double-ended iterator over map entries in key order.
pub struct Iter<'a, K, V> {
    raw: RawIter<K, V>,
    marker: PhantomData<&'a (K, V)>,
}

impl<'a, K, V> Iter<'a, K, V> {
    pub(crate) fn new(root: Option<NodePtr<K, V>>, len: usize) -> Self {
        Self {
            raw: RawIter::new(root, len),
            marker: PhantomData,
        }
    }

    fn item(position: Position<K, V>) -> (&'a K, &'a V) {
        // SAFETY: The iterator's shared borrow keeps the tree and initialized entries alive.
        unsafe {
            (
                &*position.leaf().key_pointer(position.index()),
                &*position.leaf().value_pointer(position.index()),
            )
        }
    }
}

impl<K, V> Clone for Iter<'_, K, V> {
    fn clone(&self) -> Self {
        Self {
            raw: self.raw.clone(),
            marker: PhantomData,
        }
    }
}

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        self.raw.next().map(Self::item)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.raw.nth(n).map(Self::item)
    }

    fn count(self) -> usize {
        self.raw.count()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.raw.size_hint()
    }

    fn fold<T, F: FnMut(T, Self::Item) -> T>(self, mut acc: T, mut f: F) -> T {
        let mut front = self.raw.front;
        let mut remaining = self.raw.remaining;
        while remaining != 0 {
            let Some(position) = front else {
                break;
            };
            let leaf = position.leaf();
            let start = position.index();
            // The remaining count includes neither values taken from the back
            // nor values already visited at the front of this leaf.
            let count = (leaf.len() - start).min(remaining);
            for index in start..start + count {
                acc = f(acc, Self::item(Position::new(leaf, index)));
            }
            if count == remaining {
                break;
            }
            remaining -= count;
            front = leaf.next().map(|next| Position::new(next, 0));
        }
        acc
    }
}

impl<K, V> DoubleEndedIterator for Iter<'_, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.raw.next_back().map(Self::item)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.raw.nth_back(n).map(Self::item)
    }
}

impl<K, V> ExactSizeIterator for Iter<'_, K, V> {}

impl<K, V> FusedIterator for Iter<'_, K, V> {}

// SAFETY: The iterator only reads entries through a shared tree borrow. Moving it between threads
// is safe when the referenced key and value types can be shared between threads.
unsafe impl<K: Sync, V: Sync> Send for Iter<'_, K, V> {}

// SAFETY: Shared access through the iterator only reads entries, which requires Sync payloads.
unsafe impl<K: Sync, V: Sync> Sync for Iter<'_, K, V> {}

/// A double-ended iterator over keys and mutable map values in key order.
pub struct IterMut<'a, K, V> {
    raw: RawIter<K, V>,
    marker: PhantomData<&'a mut (K, V)>,
}

impl<'a, K, V> IterMut<'a, K, V> {
    pub(crate) fn new(root: Option<NodePtr<K, V>>, len: usize) -> Self {
        Self {
            raw: RawIter::new(root, len),
            marker: PhantomData,
        }
    }

    fn item(position: Position<K, V>) -> (&'a K, &'a mut V) {
        // SAFETY: Exclusive borrowing and the remaining count yield each slot at most once.
        unsafe {
            (
                &*position.leaf().key_pointer(position.index()),
                &mut *position.leaf().value_pointer(position.index()),
            )
        }
    }
}

impl<'a, K, V> Iterator for IterMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);

    fn next(&mut self) -> Option<Self::Item> {
        self.raw.next().map(Self::item)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.raw.nth(n).map(Self::item)
    }

    fn count(self) -> usize {
        self.raw.count()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.raw.size_hint()
    }
}

impl<K, V> DoubleEndedIterator for IterMut<'_, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.raw.next_back().map(Self::item)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.raw.nth_back(n).map(Self::item)
    }
}

impl<K, V> ExactSizeIterator for IterMut<'_, K, V> {}

impl<K, V> FusedIterator for IterMut<'_, K, V> {}

// SAFETY: The iterator carries an exclusive tree borrow and yields each value slot once. Moving
// that exclusive access is safe when owned keys and values can move between threads.
unsafe impl<K: Send, V: Send> Send for IterMut<'_, K, V> {}

// SAFETY: Shared access to the iterator cannot yield entries; Sync bounds preserve its
// exclusive-borrow marker's thread-safety requirements.
unsafe impl<K: Sync, V: Sync> Sync for IterMut<'_, K, V> {}

/// A double-ended iterator over map entries selected by range bounds.
pub struct Range<'a, K, V> {
    front: Option<Position<K, V>>,
    back: Option<Position<K, V>>,
    finished: bool,
    marker: PhantomData<&'a (K, V)>,
}

impl<'a, K, V> Range<'a, K, V> {
    pub(crate) fn try_new<Q, R>(root: Option<NodePtr<K, V>>, bounds: R) -> Result<Self, RangeError>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
        R: RangeBounds<Q>,
    {
        let positions = TreeCursor::range_positions(root, bounds)?;
        let (front, back) = positions.split();
        Ok(Self {
            finished: front.is_none() || back.is_none(),
            front,
            back,
            marker: PhantomData,
        })
    }

    fn item(position: Position<K, V>) -> (&'a K, &'a V) {
        // SAFETY: The range's shared borrow keeps the selected initialized entry alive.
        unsafe {
            (
                &*position.leaf().key_pointer(position.index()),
                &*position.leaf().value_pointer(position.index()),
            )
        }
    }
}

impl<K, V> Clone for Range<'_, K, V> {
    fn clone(&self) -> Self {
        Self {
            front: self.front,
            back: self.back,
            finished: self.finished,
            marker: PhantomData,
        }
    }
}

impl<'a, K, V> Iterator for Range<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn size_hint(&self) -> (usize, Option<usize>) {
        TreeCursor::range_size_hint(self.front, self.back, self.finished)
    }

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        let Some(position) = self.front else {
            self.finished = true;
            self.back = None;
            return None;
        };
        let Some(back) = self.back else {
            self.finished = true;
            self.front = None;
            return None;
        };
        if TreeCursor::same_position(position, back) {
            self.front = None;
            self.back = None;
            self.finished = true;
        } else {
            self.front = TreeCursor::advance(position);
        }
        Some(Self::item(position))
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        let (Some(front), Some(back)) = (self.front, self.back) else {
            self.finished = true;
            self.front = None;
            self.back = None;
            return None;
        };
        let Some(position) = TreeCursor::skip_forward(front, back, n) else {
            self.front = None;
            self.back = None;
            self.finished = true;
            return None;
        };
        self.front = Some(position);
        self.next()
    }

    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }
}

impl<K, V> DoubleEndedIterator for Range<'_, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        let Some(position) = self.back else {
            self.finished = true;
            self.front = None;
            return None;
        };
        let Some(front) = self.front else {
            self.finished = true;
            self.back = None;
            return None;
        };
        if TreeCursor::same_position(position, front) {
            self.front = None;
            self.back = None;
            self.finished = true;
        } else {
            self.back = TreeCursor::retreat(position);
        }
        Some(Range::item(position))
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        let (Some(front), Some(back)) = (self.front, self.back) else {
            self.finished = true;
            self.front = None;
            self.back = None;
            return None;
        };
        let Some(position) = TreeCursor::skip_backward(back, front, n) else {
            self.front = None;
            self.back = None;
            self.finished = true;
            return None;
        };
        self.back = Some(position);
        self.next_back()
    }
}

impl<K, V> FusedIterator for Range<'_, K, V> {}

// SAFETY: The range only reads entries through a shared tree borrow. Its raw positions stay valid
// while that borrow is alive, and Sync payloads permit the borrow to cross threads.
unsafe impl<K: Sync, V: Sync> Send for Range<'_, K, V> {}

// SAFETY: Shared access through a range only reads entries, which requires Sync payloads.
unsafe impl<K: Sync, V: Sync> Sync for Range<'_, K, V> {}

/// A double-ended iterator over mutable map values selected by range bounds.
pub struct RangeMut<'a, K, V> {
    front: Option<Position<K, V>>,
    back: Option<Position<K, V>>,
    finished: bool,
    marker: PhantomData<&'a mut (K, V)>,
}

impl<'a, K, V> RangeMut<'a, K, V> {
    pub(crate) fn try_new<Q, R>(root: Option<NodePtr<K, V>>, bounds: R) -> Result<Self, RangeError>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
        R: RangeBounds<Q>,
    {
        let positions = TreeCursor::range_positions(root, bounds)?;
        let (front, back) = positions.split();
        Ok(Self {
            finished: front.is_none() || back.is_none(),
            front,
            back,
            marker: PhantomData,
        })
    }

    fn item(position: Position<K, V>) -> (&'a K, &'a mut V) {
        // SAFETY: The exclusive map borrow keeps the tree fixed, and each cursor advances before
        // yielding, so a value slot is returned at most once; key and value arrays are disjoint.
        unsafe {
            (
                &*position.leaf().key_pointer(position.index()),
                &mut *position.leaf().value_pointer(position.index()),
            )
        }
    }
}

impl<'a, K, V> Iterator for RangeMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        let (Some(position), Some(back)) = (self.front, self.back) else {
            self.finished = true;
            self.front = None;
            self.back = None;
            return None;
        };
        if TreeCursor::same_position(position, back) {
            self.front = None;
            self.back = None;
            self.finished = true;
        } else {
            self.front = TreeCursor::advance(position);
        }
        Some(Self::item(position))
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        let (Some(front), Some(back)) = (self.front, self.back) else {
            self.finished = true;
            self.front = None;
            self.back = None;
            return None;
        };
        let Some(position) = TreeCursor::skip_forward(front, back, n) else {
            self.front = None;
            self.back = None;
            self.finished = true;
            return None;
        };
        self.front = Some(position);
        self.next()
    }

    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        TreeCursor::range_size_hint(self.front, self.back, self.finished)
    }
}

impl<K, V> DoubleEndedIterator for RangeMut<'_, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        let (Some(position), Some(front)) = (self.back, self.front) else {
            self.finished = true;
            self.front = None;
            self.back = None;
            return None;
        };
        if TreeCursor::same_position(position, front) {
            self.front = None;
            self.back = None;
            self.finished = true;
        } else {
            self.back = TreeCursor::retreat(position);
        }
        Some(Self::item(position))
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        let (Some(front), Some(back)) = (self.front, self.back) else {
            self.finished = true;
            self.front = None;
            self.back = None;
            return None;
        };
        let Some(position) = TreeCursor::skip_backward(back, front, n) else {
            self.front = None;
            self.back = None;
            self.finished = true;
            return None;
        };
        self.back = Some(position);
        self.next_back()
    }
}

impl<K, V> FusedIterator for RangeMut<'_, K, V> {}

// SAFETY: Moving this iterator transfers its exclusive borrow and yields each value slot once.
unsafe impl<K: Send, V: Send> Send for RangeMut<'_, K, V> {}

// SAFETY: Shared access cannot yield values; Sync bounds preserve the exclusive-borrow marker.
unsafe impl<K: Sync, V: Sync> Sync for RangeMut<'_, K, V> {}

impl<K, V, A: Release> Detached<K, V> for Evacuation<'_, K, V, A> {
    #[inline]
    fn take(&mut self) -> Option<(K, V)> {
        self.take()
    }
}
