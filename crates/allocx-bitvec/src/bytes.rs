use allocx_core::ReserveError;
use core::{
    error::Error,
    fmt::{self, Display, Formatter},
};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicCause};

/// A portable input, output, or caller-provided wire buffer has the wrong length.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BitBufferLengthError {
    expected: usize,
    actual: usize,
}

impl BitBufferLengthError {
    pub(crate) fn check(expected: usize, actual: usize) -> Result<(), Self> {
        if expected == actual {
            Ok(())
        } else {
            Err(Self { expected, actual })
        }
    }

    /// Required number of bytes.
    #[must_use]
    pub const fn expected_bytes(self) -> usize {
        self.expected
    }

    /// Supplied number of bytes.
    #[must_use]
    pub const fn actual_bytes(self) -> usize {
        self.actual
    }
}

impl Display for BitBufferLengthError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "expected {} bytes, got {}", self.expected, self.actual)
    }
}

impl Error for BitBufferLengthError {}

/// Strict portable input was malformed, or storage for valid input was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum BitBytesError {
    /// The input must contain exactly ceil(bit length / 8) bytes.
    Length(BitBufferLengthError),
    /// Unused high bits in the final input byte must be zero.
    NonZeroPadding,
    /// Allocation failed after length and padding were validated.
    Reserve(ReserveError),
}

impl Display for BitBytesError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length(error) => Display::fmt(error, f),
            Self::NonZeroPadding => f.write_str("nonzero BitVec padding"),
            Self::Reserve(error) => Display::fmt(error, f),
        }
    }
}

impl Error for BitBytesError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Length(error) => Some(error),
            Self::Reserve(error) => Some(error),
            Self::NonZeroPadding => None,
        }
    }
}

#[cfg(feature = "panic-api")]
impl DescribePanic for BitBytesError {
    fn panic_cause(&self) -> PanicCause {
        match self {
            Self::Length(error) => PanicCause::byte_length(error.expected, error.actual),
            Self::NonZeroPadding => PanicCause::nonzero_padding(),
            Self::Reserve(error) => PanicCause::reserve(*error),
        }
    }
}

impl BitBytesError {
    pub(crate) fn validate(bytes: &[u8], bits: usize) -> Result<(), Self> {
        BitBufferLengthError::check(bits.div_ceil(8), bytes.len()).map_err(Self::Length)?;
        let tail = bits % 8;
        if tail != 0 && bytes.last().is_some_and(|&b| b >> tail != 0) {
            return Err(Self::NonZeroPadding);
        }
        Ok(())
    }
}
