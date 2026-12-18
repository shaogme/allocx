use core::{
    iter::FusedIterator,
    slice::{Iter as Slice, IterMut as SliceMut},
};

use allocx_core::{Release, typed::Remainder};

use crate::store::Entry;

/// Shared iteration in rank order, independent of the hash directory.
pub struct Iter<'a, K, V> {
    entries: Slice<'a, Entry<K, V>>,
}

/// Exclusive iteration over values. Keys are never mutably borrowed.
pub struct IterMut<'a, K, V> {
    entries: SliceMut<'a, Entry<K, V>>,
}

/// Owns the remaining entries and the entry block's allocator and ticket.
/// The directory has already been returned.
pub struct IntoIter<K, V, A: Release> {
    entries: Remainder<Entry<K, V>, A>,
}

impl<'a, K, V> Iter<'a, K, V> {
    pub(crate) fn new(entries: &'a [Entry<K, V>]) -> Self {
        Self {
            entries: entries.iter(),
        }
    }
}

impl<'a, K, V> IterMut<'a, K, V> {
    pub(crate) fn new(entries: &'a mut [Entry<K, V>]) -> Self {
        Self {
            entries: entries.iter_mut(),
        }
    }
}

impl<K, V, A: Release> IntoIter<K, V, A> {
    pub(crate) const fn new(entries: Remainder<Entry<K, V>, A>) -> Self {
        Self { entries }
    }
}

impl<K, V> Clone for Iter<'_, K, V> {
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
        }
    }
}

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.entries.next().map(|entry| (&entry.key, &entry.value))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.entries.size_hint()
    }

    fn count(self) -> usize {
        self.entries.len()
    }
}

impl<K, V> DoubleEndedIterator for Iter<'_, K, V> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.entries
            .next_back()
            .map(|entry| (&entry.key, &entry.value))
    }
}

impl<K, V> ExactSizeIterator for Iter<'_, K, V> {}

impl<K, V> FusedIterator for Iter<'_, K, V> {}

impl<'a, K, V> Iterator for IterMut<'a, K, V> {
    type Item = (&'a K, &'a mut V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.entries
            .next()
            .map(|entry| (&entry.key, &mut entry.value))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.entries.size_hint()
    }

    fn count(self) -> usize {
        self.entries.len()
    }
}

impl<K, V> DoubleEndedIterator for IterMut<'_, K, V> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.entries
            .next_back()
            .map(|entry| (&entry.key, &mut entry.value))
    }
}

impl<K, V> ExactSizeIterator for IterMut<'_, K, V> {}

impl<K, V> FusedIterator for IterMut<'_, K, V> {}

impl<K, V, A: Release> Iterator for IntoIter<K, V, A> {
    type Item = (K, V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.entries.next().map(|entry| (entry.key, entry.value))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.entries.size_hint()
    }
}

impl<K, V, A: Release> DoubleEndedIterator for IntoIter<K, V, A> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.entries
            .next_back()
            .map(|entry| (entry.key, entry.value))
    }
}

impl<K, V, A: Release> ExactSizeIterator for IntoIter<K, V, A> {}

impl<K, V, A: Release> FusedIterator for IntoIter<K, V, A> {}
