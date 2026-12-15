use core::{iter::FusedIterator, ops::Range};

use allocx_core::{RawBuffer, Release, ReserveError};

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
pub struct Drain<'a, T, A: Release> {
    buffer: &'a mut RawBuffer<T, A>,
    front: usize,
    back: usize,
}

impl<'a, T, A: Release> Drain<'a, T, A> {
    /// # Safety
    ///
    /// `front..back` must be an initialized, exclusively owned range inside
    /// `buffer`, no longer counted in the parent's length.
    pub(crate) unsafe fn from_tail(
        buffer: &'a mut RawBuffer<T, A>,
        front: usize,
        back: usize,
    ) -> Self {
        Self {
            buffer,
            front,
            back,
        }
    }
}

impl<T, A: Release> Iterator for Drain<'_, T, A> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        if self.front == self.back {
            return None;
        }
        let index = self.front;
        self.front += 1;
        // SAFETY: The cursor retired this initialized element exactly once. ZST
        // reads use the aligned dangling pointer and transfer one logical value.
        Some(unsafe { self.buffer.as_mut_ptr().add(index).read() })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.back - self.front;
        (remaining, Some(remaining))
    }
}

impl<T, A: Release> DoubleEndedIterator for Drain<'_, T, A> {
    fn next_back(&mut self) -> Option<T> {
        if self.front == self.back {
            return None;
        }
        self.back -= 1;
        // SAFETY: The original last remaining value was just retired from the range.
        Some(unsafe { self.buffer.as_mut_ptr().add(self.back).read() })
    }
}

impl<T, A: Release> ExactSizeIterator for Drain<'_, T, A> {}

impl<T, A: Release> FusedIterator for Drain<'_, T, A> {}

impl<T, A: Release> Drop for Drain<'_, T, A> {
    fn drop(&mut self) {
        while self.front < self.back {
            let index = self.front;
            self.front += 1;
            // SAFETY: Advance before invoking Drop. Unwinding may leak the
            // remainder but cannot retry it or touch the survivor prefix.
            unsafe { self.buffer.as_mut_ptr().add(index).drop_in_place() };
        }
    }
}
