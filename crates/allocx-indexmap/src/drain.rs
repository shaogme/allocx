use core::iter::FusedIterator;

use allocx_core::{Release, typed::Tail};

use crate::store::Entry;

/// Removed entries in their original order. The map no longer contains these
/// entries, even if this iterator is forgotten. Drop normally destroys the rest.
pub struct Drain<'a, K, V, A: Release> {
    tail: Tail<'a, Entry<K, V>, A>,
}

impl<'a, K, V, A: Release> Drain<'a, K, V, A> {
    pub(crate) const fn new(tail: Tail<'a, Entry<K, V>, A>) -> Self {
        Self { tail }
    }
}

impl<K, V, A: Release> Iterator for Drain<'_, K, V, A> {
    type Item = (K, V);

    fn next(&mut self) -> Option<Self::Item> {
        self.tail.next().map(|e| (e.key, e.value))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.tail.size_hint()
    }
}

impl<K, V, A: Release> DoubleEndedIterator for Drain<'_, K, V, A> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.tail.next_back().map(|e| (e.key, e.value))
    }
}

impl<K, V, A: Release> ExactSizeIterator for Drain<'_, K, V, A> {}

impl<K, V, A: Release> FusedIterator for Drain<'_, K, V, A> {}
