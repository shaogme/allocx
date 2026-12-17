use core::{iter::FusedIterator, ops::Range};

use allocx_core::{
    Release, ReserveError,
    typed::{Exact, Mode, Remainder, Tail},
};

/// An invalid half-open vector range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RangeError {
    /// The start exceeds the end, or the end exceeds the vector length.
    InvalidBounds,
}

impl RangeError {
    pub(crate) fn checked_len(range: &Range<usize>, len: usize) -> Result<usize, Self> {
        if range.end > len {
            return Err(Self::InvalidBounds);
        }
        range
            .end
            .checked_sub(range.start)
            .ok_or(Self::InvalidBounds)
    }
}

/// The reason a vector exchange left both inputs unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SpliceError {
    /// The requested range is invalid for the destination.
    Range(RangeError),
    /// The destination could not grow to receive the replacements.
    Reserve(ReserveError),
    /// The exchange vector could not grow to receive the removed values.
    ExchangeReserve(ReserveError),
}

/// An exclusive drain over values already moved out of the parent's logical prefix.
///
/// Dropping the drain destroys unconsumed values but never releases the buffer.
/// Forgetting it leaks just those values; the full surviving prefix and suffix
/// remain available in the parent.
///
/// ```compile_fail,E0499
/// use allocx_core::Release;
/// use allocx_vec::Vec;
///
/// fn reuse_too_early<A: Release>(v: &mut Vec<u8, A>) {
///     let Ok(mut drain) = v.try_drain(0..1) else { return };
///     v.clear(); // storage is exclusively borrowed until the drain goes away
///     let _ = drain.next();
/// }
/// ```
pub struct Drain<'a, T, A: Release, M: Mode<A> = Exact> {
    inner: Tail<'a, T, A, M>,
}

impl<'a, T, A: Release, M: Mode<A>> Drain<'a, T, A, M> {
    pub(super) fn new(inner: Tail<'a, T, A, M>) -> Self {
        Self { inner }
    }
}

impl<T, A: Release, M: Mode<A>> Iterator for Drain<'_, T, A, M> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        self.inner.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<T, A: Release, M: Mode<A>> DoubleEndedIterator for Drain<'_, T, A, M> {
    fn next_back(&mut self) -> Option<T> {
        self.inner.next_back()
    }
}

impl<T, A: Release, M: Mode<A>> ExactSizeIterator for Drain<'_, T, A, M> {}

impl<T, A: Release, M: Mode<A>> FusedIterator for Drain<'_, T, A, M> {}

/// An owning, double-ended iterator that releases its backing block on drop.
pub struct IntoIter<T, A: Release, M: Mode<A> = Exact> {
    inner: Remainder<T, A, M>,
}

impl<T, A: Release, M: Mode<A>> IntoIter<T, A, M> {
    pub(super) fn new(inner: Remainder<T, A, M>) -> Self {
        Self { inner }
    }
}

impl<T, A: Release, M: Mode<A>> Iterator for IntoIter<T, A, M> {
    type Item = T;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<T, A: Release, M: Mode<A>> DoubleEndedIterator for IntoIter<T, A, M> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back()
    }
}

impl<T, A: Release, M: Mode<A>> ExactSizeIterator for IntoIter<T, A, M> {}

impl<T, A: Release, M: Mode<A>> FusedIterator for IntoIter<T, A, M> {}
