mod projections;

pub use projections::{Keys, Values, ValuesMut};

use core::{
    fmt::{self, Debug, Formatter},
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

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.entries.nth(n).map(|entry| (&entry.key, &entry.value))
    }

    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }

    fn fold<B, F>(self, init: B, f: F) -> B
    where
        F: FnMut(B, Self::Item) -> B,
    {
        self.entries
            .map(|entry| (&entry.key, &entry.value))
            .fold(init, f)
    }
}

impl<K, V> DoubleEndedIterator for Iter<'_, K, V> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.entries
            .next_back()
            .map(|entry| (&entry.key, &entry.value))
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.entries
            .nth_back(n)
            .map(|entry| (&entry.key, &entry.value))
    }

    fn rfold<B, F>(self, init: B, f: F) -> B
    where
        F: FnMut(B, Self::Item) -> B,
    {
        self.entries
            .map(|entry| (&entry.key, &entry.value))
            .rfold(init, f)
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

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.entries
            .nth(n)
            .map(|entry| (&entry.key, &mut entry.value))
    }

    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }

    fn fold<B, F>(self, init: B, f: F) -> B
    where
        F: FnMut(B, Self::Item) -> B,
    {
        self.entries
            .map(|entry| (&entry.key, &mut entry.value))
            .fold(init, f)
    }
}

impl<K, V> DoubleEndedIterator for IterMut<'_, K, V> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.entries
            .next_back()
            .map(|entry| (&entry.key, &mut entry.value))
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.entries
            .nth_back(n)
            .map(|entry| (&entry.key, &mut entry.value))
    }

    fn rfold<B, F>(self, init: B, f: F) -> B
    where
        F: FnMut(B, Self::Item) -> B,
    {
        self.entries
            .map(|entry| (&entry.key, &mut entry.value))
            .rfold(init, f)
    }
}

impl<K, V> ExactSizeIterator for IterMut<'_, K, V> {}

impl<K, V> FusedIterator for IterMut<'_, K, V> {}

impl<K, V, A: Release> Iterator for IntoIter<K, V, A> {
    type Item = (K, V);

    fn count(self) -> usize {
        self.entries.len()
    }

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

impl<K, V> Default for Iter<'_, K, V> {
    fn default() -> Self {
        Self {
            entries: Slice::default(),
        }
    }
}

impl<K: Debug, V: Debug> Debug for Iter<'_, K, V> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}

impl<K, V> IterMut<'_, K, V> {
    /// Reborrows just the unconsumed entries for reading, without advancing the iterator.
    pub fn remaining(&self) -> Iter<'_, K, V> {
        Iter::new(self.entries.as_slice())
    }
}

impl<K: Debug, V: Debug> Debug for IterMut<'_, K, V> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.remaining()).finish()
    }
}

impl<K, V, A: Release> Debug for IntoIter<K, V, A> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("IntoIter")
            .field("remaining", &self.len())
            .finish()
    }
}
