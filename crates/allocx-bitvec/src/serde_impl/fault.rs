//! Typed faults detected by this codec, independent of the format's error type.
use allocx_core::ReserveError;
use core::{
    convert::Infallible,
    error::Error,
    fmt::{self, Display, Formatter},
};
use serde::de::Error as DeError;

/// Final action after validating both the payload and the enclosing tuple.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Finish {
    /// Keep the allocation obtained during decoding (the default).
    Keep,
    /// Reissue for exactly the live words if needed; failure rejects the value.
    ExactWords,
}

/// Which storage operation failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodeStep {
    /// Materializing the received payload.
    Payload,
    /// Finishing an otherwise valid tuple with exact word capacity.
    Finish,
}

/// A structural defect detected by the BitVec visitor, not by the underlying format.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum BitWireFault {
    /// First tuple field absent.
    MissingVersion,
    /// The input selected an unknown protocol version.
    UnsupportedVersion(u8),
    /// Second tuple field absent.
    MissingLength,
    /// The declared bit count does not fit this target.
    LengthOverflow(u64),
    /// The declared bit count exceeds the selected limit.
    LimitExceeded {
        /// Declared bit count.
        bits: usize,
        /// Accepted bit count.
        max_bits: usize,
    },
    /// The payload field itself is absent.
    MissingPayload,
    /// The payload ended before ceil(bit length / 8) octets.
    ShortPayload,
    /// A payload element exists past the declared octet count.
    LongPayload,
    /// An unused high bit of the last octet is set.
    NonZeroPadding,
    /// Another field follows the payload inside the tuple.
    ExtraField,
}

/// Typed result of a seed's explicit decode entry point.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum BitDecodeError<F> {
    /// Failure raised by the deserializer, including its own type, EOF and I/O errors.
    Format(F),
    /// The visitor observed an invalid BitVec value.
    Wire(BitWireFault),
    /// The selected domain could not supply or reissue a block.
    Storage {
        /// Stage at which the allocation failed.
        step: DecodeStep,
        /// Original allocator/policy failure.
        error: ReserveError,
    },
}

#[derive(Default)]
pub(super) struct FaultSlot(Option<BitDecodeError<Infallible>>);

impl Display for BitWireFault {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingVersion => f.write_str("missing BitVec version"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported BitVec version {v}"),
            Self::MissingLength => f.write_str("missing BitVec bit length"),
            Self::LengthOverflow(n) => write!(f, "BitVec length {n} exceeds target usize"),
            Self::LimitExceeded { bits, max_bits } => {
                write!(f, "BitVec length {bits} exceeds limit {max_bits}")
            }
            Self::MissingPayload => f.write_str("missing BitVec payload"),
            Self::ShortPayload => f.write_str("truncated BitVec octets"),
            Self::LongPayload => f.write_str("surplus BitVec octets"),
            Self::NonZeroPadding => f.write_str("nonzero BitVec padding"),
            Self::ExtraField => f.write_str("surplus BitVec tuple field"),
        }
    }
}

impl Error for BitWireFault {}

impl<F: Display> Display for BitDecodeError<F> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format(error) => write!(f, "BitVec format: {error}"),
            Self::Wire(fault) => Display::fmt(fault, f),
            Self::Storage { step, error } => write!(f, "BitVec storage ({step:?}): {error}"),
        }
    }
}

impl<F: Error + 'static> Error for BitDecodeError<F> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Format(f) => Some(f),
            Self::Wire(f) => Some(f),
            Self::Storage { error, .. } => Some(error),
        }
    }
}

impl FaultSlot {
    #[cold]
    #[inline(never)]
    pub(super) fn wire<E: DeError>(&mut self, fault: BitWireFault) -> E {
        E::custom(self.0.get_or_insert(BitDecodeError::Wire(fault)))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn storage<E: DeError>(&mut self, step: DecodeStep, error: ReserveError) -> E {
        E::custom(
            self.0
                .get_or_insert(BitDecodeError::Storage { step, error }),
        )
    }

    pub(super) fn classify<T, F>(self, parsed: Result<T, F>) -> Result<T, BitDecodeError<F>> {
        match self.0 {
            None => parsed.map_err(BitDecodeError::Format),
            Some(BitDecodeError::Wire(f)) => Err(BitDecodeError::Wire(f)),
            Some(BitDecodeError::Storage { step, error }) => {
                Err(BitDecodeError::Storage { step, error })
            }
            Some(BitDecodeError::Format(never)) => match never {},
        }
    }
}
