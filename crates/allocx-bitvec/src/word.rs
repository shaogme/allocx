//! Geometry shared by the packed owner and its cursors.

use core::{
    error::Error,
    fmt::{self, Display, Formatter},
};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicCause, Unit};

pub(crate) struct Word;

impl Word {
    pub(crate) const fn width() -> usize {
        usize::BITS as usize
    }

    /// Zero remainder means a whole last word, not an empty mask.
    pub(crate) const fn tail_mask(remainder: usize) -> usize {
        debug_assert!(remainder < Self::width());
        if remainder == 0 {
            usize::MAX
        } else {
            (1usize << remainder) - 1
        }
    }
}

/// An out-of-range bit was not read or modified.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BitIndexError {
    index: usize,
    len: usize,
}

/// A binary operation needs equal lengths. Neither operand is changed on error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BitLengthMismatch {
    left: usize,
    right: usize,
}

impl BitIndexError {
    pub(crate) const fn new(index: usize, len: usize) -> Self {
        Self { index, len }
    }

    /// The rejected index.
    pub const fn index(self) -> usize {
        self.index
    }

    /// The number of bits at validation.
    pub const fn bit_len(self) -> usize {
        self.len
    }
}

impl BitLengthMismatch {
    pub(crate) const fn new(left: usize, right: usize) -> Self {
        Self { left, right }
    }

    /// Left operand length, in bits.
    pub const fn left_len(self) -> usize {
        self.left
    }

    /// Right operand length, in bits.
    pub const fn right_len(self) -> usize {
        self.right
    }
}

impl Display for BitIndexError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "bit index {} outside length {}",
            self.index(),
            self.bit_len()
        )
    }
}

impl Error for BitIndexError {}

impl Display for BitLengthMismatch {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "bit lengths differ: {} and {}",
            self.left_len(),
            self.right_len()
        )
    }
}

impl Error for BitLengthMismatch {}

#[cfg(feature = "panic-api")]
impl DescribePanic for BitIndexError {
    fn panic_cause(&self) -> PanicCause {
        PanicCause::bounds(self.index(), self.bit_len(), Unit::Bits)
    }
}
