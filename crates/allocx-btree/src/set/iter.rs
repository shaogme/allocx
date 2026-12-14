use core::{cmp::Ordering, iter::FusedIterator};

use allocx_core::Release;

use crate::iter::{IntoIter, Iter, Range};

/// A double-ended iterator over set values in sorted order.
pub struct SetIter<'a, K> {
    inner: Iter<'a, K, ()>,
}

/// A double-ended iterator over set values selected by a range.
pub struct SetRange<'a, K> {
    inner: Range<'a, K, ()>,
}

/// An owning double-ended iterator over set values in sorted order.
pub struct SetIntoIter<K, A: Release> {
    inner: IntoIter<K, (), A>,
}

#[derive(Clone, Copy)]
pub(super) enum SetOperationKind {
    Union,
    Intersection,
    Difference,
    SymmetricDifference,
}

/// A sorted iterator over a set union, intersection, difference, or symmetric difference.
pub struct SetOperation<'a, K> {
    left: SetIter<'a, K>,
    right: SetIter<'a, K>,
    left_next: Option<&'a K>,
    right_next: Option<&'a K>,
    kind: SetOperationKind,
}

impl<K> Clone for SetIter<'_, K> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<K> Clone for SetRange<'_, K> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<'a, K> SetIter<'a, K> {
    pub(super) fn new(inner: Iter<'a, K, ()>) -> Self {
        Self { inner }
    }
}

impl<'a, K> SetRange<'a, K> {
    pub(super) fn new(inner: Range<'a, K, ()>) -> Self {
        Self { inner }
    }
}

impl<K, A: Release> SetIntoIter<K, A> {
    pub(super) fn new(inner: IntoIter<K, (), A>) -> Self {
        Self { inner }
    }
}

impl<'a, K> SetOperation<'a, K> {
    pub(super) fn new(left: SetIter<'a, K>, right: SetIter<'a, K>, kind: SetOperationKind) -> Self {
        Self {
            left,
            right,
            left_next: None,
            right_next: None,
            kind,
        }
    }
}

impl<'a, K: Ord> Iterator for SetOperation<'a, K> {
    type Item = &'a K;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.left_next.is_none() {
                self.left_next = self.left.next();
            }
            if self.right_next.is_none() {
                self.right_next = self.right.next();
            }
            match (self.left_next, self.right_next) {
                (None, None) => return None,
                (Some(left), None) => {
                    self.left_next = None;
                    if matches!(
                        self.kind,
                        SetOperationKind::Union
                            | SetOperationKind::Difference
                            | SetOperationKind::SymmetricDifference
                    ) {
                        return Some(left);
                    }
                }
                (None, Some(right)) => {
                    self.right_next = None;
                    if matches!(
                        self.kind,
                        SetOperationKind::Union | SetOperationKind::SymmetricDifference
                    ) {
                        return Some(right);
                    }
                }
                (Some(left), Some(right)) => match left.cmp(right) {
                    Ordering::Less => {
                        self.left_next = None;
                        if matches!(
                            self.kind,
                            SetOperationKind::Union
                                | SetOperationKind::Difference
                                | SetOperationKind::SymmetricDifference
                        ) {
                            return Some(left);
                        }
                    }
                    Ordering::Greater => {
                        self.right_next = None;
                        if matches!(
                            self.kind,
                            SetOperationKind::Union | SetOperationKind::SymmetricDifference
                        ) {
                            return Some(right);
                        }
                    }
                    Ordering::Equal => {
                        self.left_next = None;
                        self.right_next = None;
                        if matches!(
                            self.kind,
                            SetOperationKind::Union | SetOperationKind::Intersection
                        ) {
                            return Some(left);
                        }
                    }
                },
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left_remaining = self
            .left
            .size_hint()
            .1
            .unwrap_or(0)
            .saturating_add(usize::from(self.left_next.is_some()));
        let right_remaining = self
            .right
            .size_hint()
            .1
            .unwrap_or(0)
            .saturating_add(usize::from(self.right_next.is_some()));
        (0, left_remaining.checked_add(right_remaining))
    }
}

impl<K: Ord> FusedIterator for SetOperation<'_, K> {}

impl<'a, K> Iterator for SetIter<'a, K> {
    type Item = &'a K;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|pair| pair.0)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth(n).map(|pair| pair.0)
    }

    fn fold<B, F>(self, init: B, mut f: F) -> B
    where
        F: FnMut(B, Self::Item) -> B,
    {
        self.inner.fold(init, |acc, (key, _)| f(acc, key))
    }

    fn count(self) -> usize {
        self.inner.count()
    }

    fn last(mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|pair| pair.0)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<K> DoubleEndedIterator for SetIter<'_, K> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|pair| pair.0)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n).map(|pair| pair.0)
    }
}

impl<K> ExactSizeIterator for SetIter<'_, K> {}

impl<K> FusedIterator for SetIter<'_, K> {}

impl<'a, K> Iterator for SetRange<'a, K> {
    type Item = &'a K;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|pair| pair.0)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth(n).map(|pair| pair.0)
    }

    fn count(self) -> usize {
        self.inner.count()
    }

    fn last(mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|pair| pair.0)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<K> DoubleEndedIterator for SetRange<'_, K> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|pair| pair.0)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n).map(|pair| pair.0)
    }
}

impl<K> FusedIterator for SetRange<'_, K> {}

impl<K, A: Release> Iterator for SetIntoIter<K, A> {
    type Item = K;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|pair| pair.0)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth(n).map(|pair| pair.0)
    }

    fn count(self) -> usize {
        self.inner.count()
    }

    fn last(mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|pair| pair.0)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<K, A: Release> DoubleEndedIterator for SetIntoIter<K, A> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|pair| pair.0)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n).map(|pair| pair.0)
    }
}

impl<K, A: Release> ExactSizeIterator for SetIntoIter<K, A> {}

impl<K, A: Release> FusedIterator for SetIntoIter<K, A> {}
