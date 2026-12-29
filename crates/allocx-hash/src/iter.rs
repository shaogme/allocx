use core::iter::FusedIterator;

use allocx_core::{BudgetPort, Rebuild, Release, Unmetered};

use crate::{
    backend::{Backend, Geometry, Swiss},
    storage::{Table, View, ViewMut},
    swiss::Groups,
};

#[cfg(feature = "tpht-chained")]
use crate::tpht::Chains;

/// A cursor never revisits a submitted word/slot. It is inseparable from its
/// exclusive table view: passing in unrelated metadata could invalidate that proof.
#[derive(Default)]
pub(crate) struct LiveCursor {
    cursor: usize,
    pending: u64,
}

/// An unordered, shared view of live entries.
pub struct Iter<'a, K, V> {
    view: View<'a, K, V>,
    cursor: usize,
    remaining: usize,
}

/// An exclusive traversal yielding disjoint values but never mutable keys.
pub struct IterMut<'a, K, V> {
    view: ViewMut<'a, K, V>,
    remaining: usize,
}

/// An owning iterator. Dropping it releases all remaining entries and storage.
pub struct IntoIter<K, V, A: Release, B: Backend<K> = Swiss, P: BudgetPort<Rebuild> = Unmetered> {
    table: Table<K, V, A, B, P>,
    cursor: usize,
}

/// Borrowed keys in physical traversal order.
pub struct Keys<'a, K, V>(Iter<'a, K, V>);

/// Borrowed values in physical traversal order.
pub struct Values<'a, K, V>(Iter<'a, K, V>);

/// Mutable values in physical traversal order.
pub struct ValuesMut<'a, K, V>(IterMut<'a, K, V>);

impl LiveCursor {
    #[inline(always)]
    pub(crate) fn next(&mut self, _geometry: Geometry, meta: &[u8]) -> Option<usize> {
        #[cfg(feature = "tpht-chained")]
        if !_geometry.grouped() {
            return self.next_slot(_geometry.slots(), |&i| Chains::live(meta, _geometry, i));
        }
        if self.pending == 0 {
            // Consume the contiguous live prefix directly. This is the entire
            // traversal of many small maps, with no mask to initialize.
            let start = self.cursor;
            if start >= meta.len() {
                return None;
            }
            if Groups::live(meta, start) {
                self.cursor += 1;
                return Some(start);
            }
            let (words, _) = meta.as_chunks::<8>();
            let word = start / 8;
            self.pending = Groups::live_mask(*words.get(word)?) & (u64::MAX << (start % 8 * 8));
            self.cursor = word * 8 + 8;
            while self.pending == 0 {
                self.pending = Groups::live_mask(*words.get(self.cursor / 8)?);
                self.cursor += 8;
            }
        }
        let lane = self.pending.trailing_zeros() as usize / 8;
        self.pending &= self.pending - 1;
        Some(self.cursor - 8 + lane)
    }

    #[cfg(feature = "tpht-chained")]
    fn next_slot(&mut self, slots: usize, live: impl FnMut(&usize) -> bool) -> Option<usize> {
        let slot = (self.cursor..slots).find(live)?;
        self.cursor = slot + 1;
        Some(slot)
    }
}

impl<'a, K, V> Iter<'a, K, V> {
    pub(crate) fn new(view: View<'a, K, V>, remaining: usize) -> Self {
        Self {
            view,
            cursor: 0,
            remaining,
        }
    }

    pub(crate) fn keys(self) -> Keys<'a, K, V> {
        Keys(self)
    }

    pub(crate) fn values(self) -> Values<'a, K, V> {
        Values(self)
    }
}

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let pair = self.view.next(&mut self.cursor)?;
        self.remaining -= 1;
        Some(pair)
    }

    fn fold<B, F>(self, mut acc: B, mut f: F) -> B
    where
        F: FnMut(B, Self::Item) -> B,
    {
        let Some(ctrl) = self.view.swiss() else {
            for pair in self {
                acc = f(acc, pair);
            }
            return acc;
        };
        let Self {
            view,
            cursor,
            mut remaining,
        } = self;
        if remaining == 0 {
            return acc;
        }
        // SAFETY: A set high bit below denotes exactly one initialized slot
        // in this view's Swiss metadata. Its shared borrow freezes occupancy.
        let visit = |i| unsafe { view.live_pair(i) };
        // Skip complete words and suppress the already consumed prefix in
        // the first word only. Each 16-slot group holds two complete words.
        let (chunks, _) = ctrl.as_chunks::<8>();
        let mut pending = u64::MAX << (cursor % 8 * 8);
        for (word, &bytes) in chunks.iter().enumerate().skip(cursor / 8) {
            let mut bits = Groups::live_mask(bytes) & pending;
            pending = u64::MAX;
            if bits == Groups::full_mask() {
                for i in 0..8 {
                    acc = f(acc, visit(word * 8 + i));
                }
                remaining -= 8;
            } else {
                remaining -= bits.count_ones() as usize;
                while bits != 0 {
                    acc = f(acc, visit(word * 8 + bits.trailing_zeros() as usize / 8));
                    bits &= bits - 1;
                }
            }
            if remaining == 0 {
                break;
            }
        }
        acc
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K, V> ExactSizeIterator for Iter<'_, K, V> {}

impl<K, V> FusedIterator for Iter<'_, K, V> {}

impl<'a, K, V> IterMut<'a, K, V> {
    pub(crate) fn new(view: ViewMut<'a, K, V>, remaining: usize) -> Self {
        Self { view, remaining }
    }

    pub(crate) fn values(self) -> ValuesMut<'a, K, V> {
        ValuesMut(self)
    }
}

impl<'a, K, V> Iterator for IterMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let pair = self.view.next()?;
        self.remaining -= 1;
        Some(pair)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K, V> ExactSizeIterator for IterMut<'_, K, V> {}

impl<K, V> FusedIterator for IterMut<'_, K, V> {}

impl<K, V, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>> IntoIter<K, V, A, B, P> {
    pub(crate) fn new(table: Table<K, V, A, B, P>) -> Self {
        Self { table, cursor: 0 }
    }
}

impl<K, V, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>> Iterator for IntoIter<K, V, A, B, P> {
    type Item = (K, V);

    fn next(&mut self) -> Option<Self::Item> {
        if self.table.len() == 0 {
            return None;
        }
        // SAFETY: Consuming ownership precludes further table operations.
        // Only physical scanning and destruction follow this call.
        unsafe { self.table.consume(&mut self.cursor) }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.table.len(), Some(self.table.len()))
    }
}

impl<K, V, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>> ExactSizeIterator
    for IntoIter<K, V, A, B, P>
{
}

impl<K, V, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>> FusedIterator
    for IntoIter<K, V, A, B, P>
{
}

impl<'a, K, V> Iterator for Keys<'a, K, V> {
    type Item = &'a K;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(k, _)| k)
    }

    fn fold<B, F>(self, init: B, mut f: F) -> B
    where
        F: FnMut(B, Self::Item) -> B,
    {
        self.0.fold(init, |a, (k, _)| f(a, k))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<K, V> ExactSizeIterator for Keys<'_, K, V> {}

impl<K, V> FusedIterator for Keys<'_, K, V> {}

impl<'a, K, V> Iterator for Values<'a, K, V> {
    type Item = &'a V;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(_, v)| v)
    }

    fn fold<B, F>(self, init: B, mut f: F) -> B
    where
        F: FnMut(B, Self::Item) -> B,
    {
        self.0.fold(init, |a, (_, v)| f(a, v))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<K, V> ExactSizeIterator for Values<'_, K, V> {}

impl<K, V> FusedIterator for Values<'_, K, V> {}

impl<'a, K, V> Iterator for ValuesMut<'a, K, V> {
    type Item = &'a mut V;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(_, v)| v)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<K, V> ExactSizeIterator for ValuesMut<'_, K, V> {}

impl<K, V> FusedIterator for ValuesMut<'_, K, V> {}
