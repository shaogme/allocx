use allocx_core::ReserveError;
use core::{
    error::Error,
    fmt::{self, Display, Formatter},
};

use crate::word::Word;

/// Why a copy from the same sequence could not be appended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum BitRangeError {
    /// The half-open range was reversed or exceeded the original bit length.
    Bounds {
        /// Inclusive start of the rejected range.
        start: usize,
        /// Exclusive end of the rejected range.
        end: usize,
        /// Number of bits before validation.
        len: usize,
    },
    /// The new logical length overflowed or the reservation was rejected.
    Reserve(ReserveError),
}

pub(super) struct Pending<'a> {
    slot: &'a mut usize,
    len: &'a mut usize,
    packed: usize,
    end: usize,
}

impl Display for BitRangeError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bounds { start, end, len } => {
                write!(f, "bit range {start}..{end} outside length {len}")
            }
            Self::Reserve(error) => Display::fmt(error, f),
        }
    }
}

impl Error for BitRangeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Reserve(error) => Some(error),
            Self::Bounds { .. } => None,
        }
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        *self.slot = self.packed;
        *self.len = self.end;
    }
}

impl Pending<'_> {
    /// Finishes an already initialized partial word. No issuance or iterator call
    /// occurs between receiving a bit and adding it to the unwind-visible prefix.
    pub(super) fn fill_remainder<I: Iterator<Item = bool>>(
        slot: &mut usize,
        len: &mut usize,
        input: &mut I,
    ) -> bool {
        let start = *len % Word::width();
        debug_assert_ne!(start, 0);
        let count = (Word::width() - start).min(usize::MAX - *len);
        let mut pending = Pending {
            packed: *slot,
            end: *len,
            slot,
            len,
        };
        for shift in start..start + count {
            let Some(bit) = input.next() else {
                return false;
            };
            pending.packed |= usize::from(bit) << shift;
            pending.end += 1;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::Pending;
    use crate::word::Word;

    #[test]
    fn partial_word_packing_stops_at_the_logical_length_limit() {
        let mut word = 1;
        let mut len = usize::MAX - 3;
        let mut stream = [true, false, true, false].into_iter();
        assert!(Pending::fill_remainder(&mut word, &mut len, &mut stream));
        assert_eq!(len, usize::MAX);
        assert_eq!(word, 1 | (5usize << (Word::width() - 4)));
        assert!(Pending::fill_remainder(&mut word, &mut len, &mut stream));
        assert_eq!(stream.next(), Some(false));
    }
}
