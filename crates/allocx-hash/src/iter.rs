use core::iter::FusedIterator;

use allocx_core::{BudgetPort, Rebuild, Release, Unmetered};

use crate::{
    backend::{Backend, Swiss},
    storage::{Table, View, ViewMut},
};

/// An unordered, shared view of live entries.
pub struct Iter<'a, K, V> {
    view: View<'a, K, V>,
    cursor: usize,
    remaining: usize,
}

/// An exclusive traversal yielding disjoint values but never mutable keys.
pub struct IterMut<'a, K, V> {
    view: ViewMut<'a, K, V>,
    cursor: usize,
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

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<K, V> ExactSizeIterator for Iter<'_, K, V> {}

impl<K, V> FusedIterator for Iter<'_, K, V> {}

impl<'a, K, V> IterMut<'a, K, V> {
    pub(crate) fn new(view: ViewMut<'a, K, V>, remaining: usize) -> Self {
        Self {
            view,
            cursor: 0,
            remaining,
        }
    }

    pub(crate) fn values(self) -> ValuesMut<'a, K, V> {
        ValuesMut(self)
    }
}

impl<'a, K, V> Iterator for IterMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        // SAFETY: The private cursor begins at zero, advances past every
        // yielded slot and is never copied, reset or exposed.
        let pair = unsafe { self.view.next(&mut self.cursor) }?;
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
