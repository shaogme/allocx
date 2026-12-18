use core::{cmp::Ordering, iter::FusedIterator};

use allocx_core::Release;

use crate::{
    BPlus,
    backend::Backend,
    iter::{IntoIter, Iter, Range},
};

/// A double-ended iterator over set values in sorted order.
pub struct SetIter<'a, K: 'a, B: Backend = BPlus> {
    inner: Iter<'a, K, (), B>,
}

/// A double-ended iterator over set values selected by a range.
pub struct SetRange<'a, K: 'a, B: Backend = BPlus> {
    inner: Range<'a, K, (), B>,
}

/// An owning double-ended iterator over set values in sorted order.
pub struct SetIntoIter<K, A: Release, B: Backend = BPlus> {
    inner: IntoIter<K, (), A, B>,
}

#[derive(Clone, Copy)]
pub(super) enum SetOperationKind {
    Union,
    Intersection,
    Difference,
    SymmetricDifference,
}

/// A sorted iterator over a set union, intersection, difference, or symmetric difference.
pub struct SetOperation<'a, K: 'a, B: Backend = BPlus, B2: Backend = B> {
    left: SetIter<'a, K, B>,
    right: SetIter<'a, K, B2>,
    left_next: Option<&'a K>,
    right_next: Option<&'a K>,
    kind: SetOperationKind,
}

impl<K, B: Backend> Clone for SetIter<'_, K, B> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<K, B: Backend> Clone for SetRange<'_, K, B> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<'a, K, B: Backend> SetIter<'a, K, B> {
    pub(super) fn new(inner: Iter<'a, K, (), B>) -> Self {
        Self { inner }
    }
}

impl<'a, K, B: Backend> SetRange<'a, K, B> {
    pub(super) fn new(inner: Range<'a, K, (), B>) -> Self {
        Self { inner }
    }
}

impl<K, A: Release, B: Backend> SetIntoIter<K, A, B> {
    pub(super) fn new(inner: IntoIter<K, (), A, B>) -> Self {
        Self { inner }
    }
}

impl<'a, K, B: Backend, B2: Backend> SetOperation<'a, K, B, B2> {
    pub(super) fn new(
        left: SetIter<'a, K, B>,
        right: SetIter<'a, K, B2>,
        kind: SetOperationKind,
    ) -> Self {
        Self {
            left,
            right,
            left_next: None,
            right_next: None,
            kind,
        }
    }
}

impl<'a, K: Ord, B: Backend, B2: Backend> Iterator for SetOperation<'a, K, B, B2> {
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

impl<K: Ord, B: Backend, B2: Backend> FusedIterator for SetOperation<'_, K, B, B2> {}

impl<'a, K, B: Backend> Iterator for SetIter<'a, K, B> {
    type Item = &'a K;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|pair| pair.0)
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth(n).map(|pair| pair.0)
    }

    fn fold<T, F>(self, init: T, mut f: F) -> T
    where
        F: FnMut(T, Self::Item) -> T,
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

impl<K, B: Backend> DoubleEndedIterator for SetIter<'_, K, B> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|pair| pair.0)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n).map(|pair| pair.0)
    }
}

impl<K, B: Backend> ExactSizeIterator for SetIter<'_, K, B> {}

impl<K, B: Backend> FusedIterator for SetIter<'_, K, B> {}

impl<'a, K, B: Backend> Iterator for SetRange<'a, K, B> {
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

impl<K, B: Backend> DoubleEndedIterator for SetRange<'_, K, B> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|pair| pair.0)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n).map(|pair| pair.0)
    }
}

impl<K, B: Backend> FusedIterator for SetRange<'_, K, B> {}

impl<K, A: Release, B: Backend> Iterator for SetIntoIter<K, A, B> {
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

impl<K, A: Release, B: Backend> DoubleEndedIterator for SetIntoIter<K, A, B> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|pair| pair.0)
    }

    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n).map(|pair| pair.0)
    }
}

impl<K, A: Release, B: Backend> ExactSizeIterator for SetIntoIter<K, A, B> {}

impl<K, A: Release, B: Backend> FusedIterator for SetIntoIter<K, A, B> {}
