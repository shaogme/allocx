use core::iter::FusedIterator;

use allocx_core::Release;

use crate::{BPlus, BTreeMap, backend::Backend};

/// A double-ended shared whole-tree cursor.
pub struct Iter<'a, K: 'a, V: 'a, B: Backend = BPlus> {
    inner: B::Iter<'a, K, V>,
}

/// A double-ended exclusive whole-tree cursor.
pub struct IterMut<'a, K: 'a, V: 'a, B: Backend = BPlus> {
    inner: B::IterMut<'a, K, V>,
}

/// A double-ended shared range cursor.
pub struct Range<'a, K: 'a, V: 'a, B: Backend = BPlus> {
    inner: B::Range<'a, K, V>,
}

/// A double-ended exclusive range cursor.
pub struct RangeMut<'a, K: 'a, V: 'a, B: Backend = BPlus> {
    inner: B::RangeMut<'a, K, V>,
}

/// A consuming cursor. The original allocator and concrete tree remain together.
pub struct IntoIter<K, V, A: Release, B: Backend = BPlus> {
    map: BTreeMap<K, V, A, B>,
}

/// An iterator over keys in key order.
pub struct Keys<'a, K: 'a, V: 'a, B: Backend = BPlus> {
    inner: Iter<'a, K, V, B>,
}

/// An iterator over values in key order.
pub struct Values<'a, K: 'a, V: 'a, B: Backend = BPlus> {
    inner: Iter<'a, K, V, B>,
}

/// An iterator over mutable values in key order.
pub struct ValuesMut<'a, K: 'a, V: 'a, B: Backend = BPlus> {
    inner: IterMut<'a, K, V, B>,
}

/// An allocation-free, lazy removal cursor.
pub struct ExtractIf<'a, K: 'a, V: 'a, A: Release + 'a, F, B: Backend = BPlus> {
    filter: B::Filter<'a, K, V, A>,
    predicate: F,
}

pub trait FilterCursor<K, V> {
    fn next_match(&mut self, predicate: impl FnMut(&K, &mut V) -> bool) -> Option<(K, V)>
    where
        K: Ord;

    fn size_hint(&self) -> (usize, Option<usize>);
}

impl<'a, K, V, B: Backend> Iter<'a, K, V, B> {
    #[inline]
    pub(crate) fn new(inner: B::Iter<'a, K, V>) -> Self {
        Self { inner }
    }
}

impl<K, V, B: Backend> Clone for Iter<'_, K, V, B> {
    fn clone(&self) -> Self {
        Self::new(self.inner.clone())
    }
}

impl<'a, K, V, B: Backend> Iterator for Iter<'a, K, V, B> {
    type Item = (&'a K, &'a V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth(n)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }

    #[inline]
    fn count(self) -> usize {
        self.inner.count()
    }

    #[inline]
    fn last(self) -> Option<Self::Item> {
        self.inner.last()
    }

    #[inline]
    fn fold<T, F: FnMut(T, Self::Item) -> T>(self, init: T, f: F) -> T {
        self.inner.fold(init, f)
    }
}

impl<K, V, B: Backend> DoubleEndedIterator for Iter<'_, K, V, B> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back()
    }

    #[inline]
    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n)
    }

    #[inline]
    fn rfold<T, F: FnMut(T, Self::Item) -> T>(self, init: T, f: F) -> T {
        self.inner.rfold(init, f)
    }
}

impl<K, V, B: Backend> ExactSizeIterator for Iter<'_, K, V, B> {}

impl<K, V, B: Backend> FusedIterator for Iter<'_, K, V, B> {}

impl<'a, K, V, B: Backend> IterMut<'a, K, V, B> {
    #[inline]
    pub(crate) fn new(inner: B::IterMut<'a, K, V>) -> Self {
        Self { inner }
    }
}

impl<'a, K, V, B: Backend> Iterator for IterMut<'a, K, V, B> {
    type Item = (&'a K, &'a mut V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth(n)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }

    #[inline]
    fn count(self) -> usize {
        self.inner.count()
    }

    #[inline]
    fn last(self) -> Option<Self::Item> {
        self.inner.last()
    }

    #[inline]
    fn fold<T, F: FnMut(T, Self::Item) -> T>(self, init: T, f: F) -> T {
        self.inner.fold(init, f)
    }
}

impl<K, V, B: Backend> DoubleEndedIterator for IterMut<'_, K, V, B> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back()
    }

    #[inline]
    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n)
    }

    #[inline]
    fn rfold<T, F: FnMut(T, Self::Item) -> T>(self, init: T, f: F) -> T {
        self.inner.rfold(init, f)
    }
}

impl<K, V, B: Backend> ExactSizeIterator for IterMut<'_, K, V, B> {}

impl<K, V, B: Backend> FusedIterator for IterMut<'_, K, V, B> {}

impl<'a, K, V, B: Backend> Range<'a, K, V, B> {
    #[inline]
    pub(crate) fn new(inner: B::Range<'a, K, V>) -> Self {
        Self { inner }
    }
}

impl<K, V, B: Backend> Clone for Range<'_, K, V, B> {
    fn clone(&self) -> Self {
        Self::new(self.inner.clone())
    }
}

impl<'a, K, V, B: Backend> Iterator for Range<'a, K, V, B> {
    type Item = (&'a K, &'a V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth(n)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }

    #[inline]
    fn count(self) -> usize {
        self.inner.count()
    }

    #[inline]
    fn last(self) -> Option<Self::Item> {
        self.inner.last()
    }

    #[inline]
    fn fold<T, F: FnMut(T, Self::Item) -> T>(self, init: T, f: F) -> T {
        self.inner.fold(init, f)
    }
}

impl<K, V, B: Backend> DoubleEndedIterator for Range<'_, K, V, B> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back()
    }

    #[inline]
    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n)
    }

    #[inline]
    fn rfold<T, F: FnMut(T, Self::Item) -> T>(self, init: T, f: F) -> T {
        self.inner.rfold(init, f)
    }
}

impl<K, V, B: Backend> FusedIterator for Range<'_, K, V, B> {}

impl<'a, K, V, B: Backend> RangeMut<'a, K, V, B> {
    #[inline]
    pub(crate) fn new(inner: B::RangeMut<'a, K, V>) -> Self {
        Self { inner }
    }
}

impl<'a, K, V, B: Backend> Iterator for RangeMut<'a, K, V, B> {
    type Item = (&'a K, &'a mut V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth(n)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }

    #[inline]
    fn count(self) -> usize {
        self.inner.count()
    }

    #[inline]
    fn last(self) -> Option<Self::Item> {
        self.inner.last()
    }

    #[inline]
    fn fold<T, F: FnMut(T, Self::Item) -> T>(self, init: T, f: F) -> T {
        self.inner.fold(init, f)
    }
}

impl<K, V, B: Backend> DoubleEndedIterator for RangeMut<'_, K, V, B> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back()
    }

    #[inline]
    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n)
    }

    #[inline]
    fn rfold<T, F: FnMut(T, Self::Item) -> T>(self, init: T, f: F) -> T {
        self.inner.rfold(init, f)
    }
}

impl<K, V, B: Backend> FusedIterator for RangeMut<'_, K, V, B> {}

impl<K, V, A: Release, B: Backend> From<BTreeMap<K, V, A, B>> for IntoIter<K, V, A, B> {
    fn from(map: BTreeMap<K, V, A, B>) -> Self {
        Self { map }
    }
}

impl<K, V, A: Release, B: Backend> Iterator for IntoIter<K, V, A, B> {
    type Item = (K, V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.map.pop_first()
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        if B::CLEAR_ON_EXHAUSTED_SKIP && n >= self.map.len() {
            self.map.clear();
            return None;
        }
        for _ in 0..n {
            self.next()?;
        }
        self.next()
    }

    fn count(self) -> usize {
        self.map.len()
    }

    fn last(mut self) -> Option<Self::Item> {
        self.next_back()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.map.len(), Some(self.map.len()))
    }
}

impl<K, V, A: Release, B: Backend> DoubleEndedIterator for IntoIter<K, V, A, B> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.map.pop_last()
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        if B::CLEAR_ON_EXHAUSTED_SKIP && n >= self.map.len() {
            self.map.clear();
            return None;
        }
        for _ in 0..n {
            self.next_back()?;
        }
        self.next_back()
    }
}

impl<K, V, A: Release, B: Backend> ExactSizeIterator for IntoIter<K, V, A, B> {}

impl<K, V, A: Release, B: Backend> FusedIterator for IntoIter<K, V, A, B> {}

impl<'a, K, V, B: Backend> From<Iter<'a, K, V, B>> for Keys<'a, K, V, B> {
    fn from(inner: Iter<'a, K, V, B>) -> Self {
        Self { inner }
    }
}

impl<K, V, B: Backend> Clone for Keys<'_, K, V, B> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<'a, K, V, B: Backend> Iterator for Keys<'a, K, V, B> {
    type Item = &'a K;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|pair| pair.0)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth(n).map(|pair| pair.0)
    }

    fn count(self) -> usize {
        self.inner.count()
    }

    fn last(self) -> Option<Self::Item> {
        self.inner.last().map(|pair| pair.0)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }

    #[inline]
    fn fold<T, F: FnMut(T, Self::Item) -> T>(self, init: T, mut f: F) -> T {
        self.inner.fold(init, |acc, pair| f(acc, pair.0))
    }
}

impl<K, V, B: Backend> DoubleEndedIterator for Keys<'_, K, V, B> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|pair| pair.0)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n).map(|pair| pair.0)
    }

    #[inline]
    fn rfold<T, F: FnMut(T, Self::Item) -> T>(self, init: T, mut f: F) -> T {
        self.inner.rfold(init, |acc, pair| f(acc, pair.0))
    }
}

impl<K, V, B: Backend> ExactSizeIterator for Keys<'_, K, V, B> {}

impl<K, V, B: Backend> FusedIterator for Keys<'_, K, V, B> {}

impl<'a, K, V, B: Backend> From<Iter<'a, K, V, B>> for Values<'a, K, V, B> {
    fn from(inner: Iter<'a, K, V, B>) -> Self {
        Self { inner }
    }
}

impl<K, V, B: Backend> Clone for Values<'_, K, V, B> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<'a, K, V, B: Backend> Iterator for Values<'a, K, V, B> {
    type Item = &'a V;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|pair| pair.1)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth(n).map(|pair| pair.1)
    }

    fn count(self) -> usize {
        self.inner.count()
    }

    fn last(self) -> Option<Self::Item> {
        self.inner.last().map(|pair| pair.1)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }

    #[inline]
    fn fold<T, F: FnMut(T, Self::Item) -> T>(self, init: T, mut f: F) -> T {
        self.inner.fold(init, |acc, pair| f(acc, pair.1))
    }
}

impl<K, V, B: Backend> DoubleEndedIterator for Values<'_, K, V, B> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|pair| pair.1)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n).map(|pair| pair.1)
    }

    #[inline]
    fn rfold<T, F: FnMut(T, Self::Item) -> T>(self, init: T, mut f: F) -> T {
        self.inner.rfold(init, |acc, pair| f(acc, pair.1))
    }
}

impl<K, V, B: Backend> ExactSizeIterator for Values<'_, K, V, B> {}

impl<K, V, B: Backend> FusedIterator for Values<'_, K, V, B> {}

impl<'a, K, V, B: Backend> From<IterMut<'a, K, V, B>> for ValuesMut<'a, K, V, B> {
    fn from(inner: IterMut<'a, K, V, B>) -> Self {
        Self { inner }
    }
}

impl<'a, K, V, B: Backend> Iterator for ValuesMut<'a, K, V, B> {
    type Item = &'a mut V;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|pair| pair.1)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth(n).map(|pair| pair.1)
    }

    fn count(self) -> usize {
        self.inner.count()
    }

    fn last(self) -> Option<Self::Item> {
        self.inner.last().map(|pair| pair.1)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }

    #[inline]
    fn fold<T, F: FnMut(T, Self::Item) -> T>(self, init: T, mut f: F) -> T {
        self.inner.fold(init, |acc, pair| f(acc, pair.1))
    }
}

impl<K, V, B: Backend> DoubleEndedIterator for ValuesMut<'_, K, V, B> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|pair| pair.1)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n).map(|pair| pair.1)
    }

    #[inline]
    fn rfold<T, F: FnMut(T, Self::Item) -> T>(self, init: T, mut f: F) -> T {
        self.inner.rfold(init, |acc, pair| f(acc, pair.1))
    }
}

impl<K, V, B: Backend> ExactSizeIterator for ValuesMut<'_, K, V, B> {}

impl<K, V, B: Backend> FusedIterator for ValuesMut<'_, K, V, B> {}

impl<'a, K, V, A: Release, F, B: Backend> ExtractIf<'a, K, V, A, F, B> {
    pub(crate) fn new(filter: B::Filter<'a, K, V, A>, predicate: F) -> Self {
        Self { filter, predicate }
    }
}

impl<K: Ord, V, A: Release, F: FnMut(&K, &mut V) -> bool, B: Backend> Iterator
    for ExtractIf<'_, K, V, A, F, B>
{
    type Item = (K, V);

    fn next(&mut self) -> Option<Self::Item> {
        self.filter.next_match(&mut self.predicate)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.filter.size_hint()
    }
}

impl<K: Ord, V, A: Release, F: FnMut(&K, &mut V) -> bool, B: Backend> FusedIterator
    for ExtractIf<'_, K, V, A, F, B>
{
}
