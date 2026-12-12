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
    node::{MAX_HEIGHT, NodePtr},
};

const MAX_DEPTH: usize = MAX_HEIGHT + 1;

struct EntryPointer<K, V> {
    node: NodePtr<K, V>,
    index: usize,
}

struct CursorFrame<K, V> {
    node: NodePtr<K, V>,
    state: usize,
}

impl<K, V> Copy for EntryPointer<K, V> {}

impl<K, V> Clone for EntryPointer<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K, V> Copy for CursorFrame<K, V> {}

impl<K, V> Clone for CursorFrame<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

struct Cursor<K, V> {
    frames: [MaybeUninit<CursorFrame<K, V>>; MAX_DEPTH],
    depth: usize,
    reverse: bool,
    leaf: Option<NodePtr<K, V>>,
    leaf_index: usize,
}

impl<K, V> Copy for Cursor<K, V> {}

impl<K, V> Clone for Cursor<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K, V> Cursor<K, V> {
    fn new(root: Option<NodePtr<K, V>>, reverse: bool) -> Self {
        let mut cursor = Self {
            frames: [MaybeUninit::uninit(); MAX_DEPTH],
            depth: 0,
            reverse,
            leaf: None,
            leaf_index: 0,
        };
        if let Some(root) = root {
            let state = if reverse && root.is_leaf() {
                root.len()
            } else {
                0
            };
            let _ = cursor.push(root, state);
        }
        cursor
    }

    fn push(&mut self, node: NodePtr<K, V>, state: usize) -> bool {
        let Some(slot) = self.frames.get_mut(self.depth) else {
            self.depth = 0;
            return false;
        };
        slot.write(CursorFrame { node, state });
        self.depth += 1;
        if node.is_leaf() {
            self.leaf = Some(node);
            self.leaf_index = state;
        }
        true
    }

    fn top(&self) -> Option<CursorFrame<K, V>> {
        let index = self.depth.checked_sub(1)?;
        let frame = self.frames.get(index)?;
        // SAFETY: Every frame below `depth` was initialized by `push` and has not been popped.
        Some(unsafe { *frame.assume_init_ref() })
    }

    fn set_top_state(&mut self, state: usize) -> bool {
        let Some(index) = self.depth.checked_sub(1) else {
            return false;
        };
        let Some(frame) = self.frames.get_mut(index) else {
            return false;
        };
        // SAFETY: The top frame is initialized while its index is below `depth`.
        unsafe { frame.assume_init_mut().state = state };
        true
    }

    fn pop(&mut self) {
        if let Some(index) = self.depth.checked_sub(1) {
            if let Some(frame) = self.frames.get(index) {
                // SAFETY: The top frame is initialized while its index is below the old depth.
                let frame = unsafe { frame.assume_init_ref() };
                if self.leaf.is_some_and(|leaf| leaf.ptr_eq(frame.node)) {
                    self.leaf = None;
                }
            }
            self.depth = index;
        }
    }

    fn root(&self) -> Option<NodePtr<K, V>> {
        if self.depth == 0 {
            return None;
        }
        let frame = self.frames.first()?;
        // SAFETY: A nonzero cursor depth means the root frame was initialized by `push`.
        Some(unsafe { frame.assume_init_ref().node })
    }

    fn next_pointer(&mut self) -> Option<EntryPointer<K, V>> {
        loop {
            if let Some(node) = self.leaf {
                if self.reverse {
                    if self.leaf_index > 0 {
                        self.leaf_index -= 1;
                        return Some(EntryPointer {
                            node,
                            index: self.leaf_index,
                        });
                    }
                } else if self.leaf_index < node.len() {
                    let index = self.leaf_index;
                    self.leaf_index += 1;
                    return Some(EntryPointer { node, index });
                }
                self.leaf = None;
                self.pop();
                continue;
            }
            let frame = self.top()?;
            let len = frame.node.len();
            if frame.node.is_leaf() {
                self.leaf = Some(frame.node);
                self.leaf_index = frame.state;
                continue;
            }
            let event_count = len.saturating_mul(2);
            if frame.state > event_count {
                self.pop();
                continue;
            }
            let event = frame.state;
            let _ = self.set_top_state(event + 1);
            if event % 2 == 0 {
                let child_index = if self.reverse {
                    len.saturating_sub(event / 2)
                } else {
                    event / 2
                };
                if let Some(child) = frame.node.child(child_index)
                    && !self.push(
                        child,
                        if self.reverse && child.is_leaf() {
                            child.len()
                        } else {
                            0
                        },
                    )
                {
                    return None;
                }
            } else {
                let index = if self.reverse {
                    len.saturating_sub(event / 2).saturating_sub(1)
                } else {
                    event / 2
                };
                return Some(EntryPointer {
                    node: frame.node,
                    index,
                });
            }
        }
    }

    fn lower_bound<Q>(node: NodePtr<K, V>, query: &Q) -> usize
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let keys = node.keys_pointer();
        let mut low = 0;
        let mut high = node.len();
        while low < high {
            let middle = low + (high - low) / 2;
            // SAFETY: `middle` is below the initialized key prefix returned by `node.len()`.
            let key = unsafe { &*keys.wrapping_add(middle) };
            if key.borrow().cmp(query) == Ordering::Less {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }

    fn upper_bound<Q>(node: NodePtr<K, V>, query: &Q) -> usize
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let keys = node.keys_pointer();
        let mut low = 0;
        let mut high = node.len();
        while low < high {
            let middle = low + (high - low) / 2;
            // SAFETY: `middle` is below the initialized key prefix returned by `node.len()`.
            let key = unsafe { &*keys.wrapping_add(middle) };
            if key.borrow().cmp(query) == Ordering::Greater {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        low
    }

    fn seek_forward<Q>(root: Option<NodePtr<K, V>>, bound: Bound<&Q>) -> Self
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let mut cursor = Self::new(None, false);
        let Some(mut node) = root else {
            return cursor;
        };
        loop {
            let index = match bound {
                Bound::Included(query) => Self::lower_bound(node, query),
                Bound::Excluded(query) => Self::upper_bound(node, query),
                Bound::Unbounded => 0,
            };
            if node.is_leaf() {
                let _ = cursor.push(node, index);
                return cursor;
            }
            let state = index.saturating_mul(2).saturating_add(1);
            if !cursor.push(node, state) {
                return Self::new(None, false);
            }
            let Some(child) = node.child(index) else {
                return Self::new(None, false);
            };
            node = child;
        }
    }

    fn seek_reverse<Q>(root: Option<NodePtr<K, V>>, bound: Bound<&Q>) -> Self
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let mut cursor = Self::new(None, true);
        let Some(mut node) = root else {
            return cursor;
        };
        loop {
            let index = match bound {
                Bound::Included(query) => Self::upper_bound(node, query),
                Bound::Excluded(query) => Self::lower_bound(node, query),
                Bound::Unbounded => node.len(),
            };
            if node.is_leaf() {
                let _ = cursor.push(node, index);
                return cursor;
            }
            let state = node
                .len()
                .saturating_sub(index)
                .saturating_mul(2)
                .saturating_add(1);
            if !cursor.push(node, state) {
                return Self::new(None, true);
            }
            let Some(child) = node.child(index) else {
                return Self::new(None, true);
            };
            node = child;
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
            front: Cursor::new(root, false),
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

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let pointer = self.front.next_pointer()?;
        self.remaining -= 1;
        Some(Self::item(pointer))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K, V> DoubleEndedIterator for Iter<'_, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        if self.back.is_none() {
            self.back = Some(Cursor::new(self.front.root(), true));
        }
        let pointer = self.back.as_mut()?.next_pointer()?;
        self.remaining -= 1;
        Some(Iter::item(pointer))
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
            front: Cursor::new(root, false),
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

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let pointer = self.front.next_pointer()?;
        self.remaining -= 1;
        Some(Self::item(pointer))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K, V> DoubleEndedIterator for IterMut<'_, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        if self.back.is_none() {
            self.back = Some(Cursor::new(self.front.root(), true));
        }
        let pointer = self.back.as_mut()?.next_pointer()?;
        self.remaining -= 1;
        Some(IterMut::item(pointer))
    }
}

impl<K, V> ExactSizeIterator for IterMut<'_, K, V> {}

impl<K, V> FusedIterator for IterMut<'_, K, V> {}

/// A double-ended iterator over the map entries selected by a key range.
pub struct Range<'a, K, V> {
    front: Cursor<K, V>,
    back: Cursor<K, V>,
    front_item: Option<EntryPointer<K, V>>,
    back_item: Option<EntryPointer<K, V>>,
    remaining: usize,
    finished: bool,
    marker: PhantomData<&'a (K, V)>,
}

impl<'a, K, V> Range<'a, K, V> {
    pub(crate) fn new<Q, R>(
        root: Option<NodePtr<K, V>>,
        len: usize,
        bounds: R,
    ) -> Result<Self, RangeError>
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
        let mut front = Cursor::seek_forward(root, start);
        let mut back = Cursor::seek_reverse(root, end);
        let front_item = front.next_pointer();
        let back_item = back.next_pointer();
        let candidates_ordered = match (front_item, back_item) {
            (Some(front), Some(back))
                if front.node.ptr_eq(back.node) && front.index == back.index =>
            {
                true
            }
            (Some(front), Some(back)) => {
                // SAFETY: Both cursors point to initialized keys in the borrowed immutable tree.
                let front_key = unsafe { &*front.node.key(front.index) }.borrow();
                // SAFETY: Both cursors point to initialized keys in the borrowed immutable tree.
                let back_key = unsafe { &*back.node.key(back.index) }.borrow();
                front_key.cmp(back_key) != Ordering::Greater
            }
            _ => false,
        };
        let finished = len == 0 || !candidates_ordered;
        Ok(Self {
            front,
            back,
            front_item,
            back_item,
            remaining: len,
            finished,
            marker: PhantomData,
        })
    }

    fn endpoints_meet(&self) -> bool {
        match (self.front_item, self.back_item) {
            (Some(front), Some(back)) => front.node.ptr_eq(back.node) && front.index == back.index,
            _ => false,
        }
    }

    fn item(pointer: EntryPointer<K, V>) -> (&'a K, &'a V) {
        // SAFETY: Range keeps a shared map borrow and each cursor slot is initialized.
        unsafe {
            (
                &*pointer.node.key(pointer.index),
                &*pointer.node.value(pointer.index),
            )
        }
    }
}

impl<'a, K, V> Iterator for Range<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished || self.remaining == 0 {
            return None;
        }
        let endpoints_meet = self.endpoints_meet();
        let pointer = self.front_item.take()?;
        if endpoints_meet {
            self.back_item = None;
            self.finished = true;
        } else {
            self.front_item = self.front.next_pointer();
            if self.front_item.is_none() {
                self.finished = true;
            }
        }
        self.remaining -= 1;
        Some(Self::item(pointer))
    }
}

impl<K, V> DoubleEndedIterator for Range<'_, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.finished || self.remaining == 0 {
            return None;
        }
        let endpoints_meet = self.endpoints_meet();
        let pointer = self.back_item.take()?;
        if endpoints_meet {
            self.front_item = None;
            self.finished = true;
        } else {
            self.back_item = self.back.next_pointer();
            if self.back_item.is_none() {
                self.finished = true;
            }
        }
        self.remaining -= 1;
        Some(Range::item(pointer))
    }
}

impl<K, V> FusedIterator for Range<'_, K, V> {}
