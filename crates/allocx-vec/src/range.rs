use core::{iter::FusedIterator, ops::Range};

use allocx_core::{
    Release, ReserveError,
    typed::{Remainder, Tail},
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

/// Which owner needed a larger buffer for an immediate range exchange.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExchangeSide {
    /// The vector whose range is replaced.
    Destination,
    /// The vector that receives the removed values.
    Exchange,
}

/// An invalid range or the unique growing side's precommit failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ExchangeError {
    /// The half-open range is invalid for the destination.
    Range(RangeError),
    /// The final element count, selected policy, or endpoint refused the exchange.
    Reserve {
        /// Only this side needed additional capacity.
        side: ExchangeSide,
        /// The original reservation error, not a replacement allocation diagnosis.
        cause: ReserveError,
    },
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
pub struct Drain<'a, T, A: Release> {
    inner: Tail<'a, T, A>,
}

impl<'a, T, A: Release> Drain<'a, T, A> {
    pub(super) fn new(inner: Tail<'a, T, A>) -> Self {
        Self { inner }
    }
}

impl<T, A: Release> Iterator for Drain<'_, T, A> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        self.inner.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<T, A: Release> DoubleEndedIterator for Drain<'_, T, A> {
    fn next_back(&mut self) -> Option<T> {
        self.inner.next_back()
    }
}

impl<T, A: Release> ExactSizeIterator for Drain<'_, T, A> {}

impl<T, A: Release> FusedIterator for Drain<'_, T, A> {}

/// An owning, double-ended iterator that releases its backing block on drop.
pub struct IntoIter<T, A: Release> {
    inner: Remainder<T, A>,
}

impl<T, A: Release> IntoIter<T, A> {
    pub(super) fn new(inner: Remainder<T, A>) -> Self {
        Self { inner }
    }
}

impl<T, A: Release> Iterator for IntoIter<T, A> {
    type Item = T;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<T, A: Release> DoubleEndedIterator for IntoIter<T, A> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back()
    }
}

impl<T, A: Release> ExactSizeIterator for IntoIter<T, A> {}

impl<T, A: Release> FusedIterator for IntoIter<T, A> {}
