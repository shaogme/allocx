use core::fmt::{self, Display, Formatter};

use crate::{RefCountError, ReserveError, report::allocation::Reserve};

/// Unit of a checked index and its corresponding length.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unit {
    /// UTF-8 or other byte offsets.
    Bytes,
    /// Bit offsets.
    Bits,
    /// Logical element positions.
    Elements,
}

impl Unit {
    const fn name(self) -> &'static str {
        match self {
            Self::Bytes => "bytes",
            Self::Bits => "bits",
            Self::Elements => "elements",
        }
    }
}

/// Known role of an absent lookup key, node or endpoint.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    /// Lookup key.
    Key,
    /// Forest subject.
    Subject,
    /// Forest parent.
    Parent,
    /// Forest insertion anchor.
    Anchor,
    /// Edge source.
    Source,
    /// Edge target.
    Target,
}

impl Role {
    const fn name(self) -> &'static str {
        match self {
            Self::Key => "key",
            Self::Subject => "subject",
            Self::Parent => "parent",
            Self::Anchor => "anchor",
            Self::Source => "source",
            Self::Target => "target",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Detail {
    Reserve(ReserveError),
    Bounds {
        index: usize,
        len: usize,
        unit: Unit,
    },
    ByteLength {
        expected: usize,
        actual: usize,
    },
    NonzeroPadding,
    NotCharBoundary(usize),
    InvalidBounds,
    Missing(Role),
    InconsistentOrder,
    RefCount(RefCountError),
    Format {
        original_bytes: usize,
        appended_bytes: usize,
        reserve: Option<ReserveError>,
    },
    External {
        domain: u16,
        code: u16,
    },
}

/// A closed, bounded set of causes. No variant borrows user data or calls a
/// payload's formatter. External domains can use their own finite numeric codes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PanicCause(Detail);

impl PanicCause {
    /// Retains the full reserve reason, including both ends of an allocation summary.
    pub const fn reserve(error: ReserveError) -> Self {
        Self(Detail::Reserve(error))
    }

    /// Records a checked position and the logical length in the same unit.
    pub const fn bounds(index: usize, len: usize, unit: Unit) -> Self {
        Self(Detail::Bounds { index, len, unit })
    }

    /// Records the required and supplied lengths of an exactly sized byte buffer.
    pub const fn byte_length(expected: usize, actual: usize) -> Self {
        Self(Detail::ByteLength { expected, actual })
    }

    /// Records nonzero padding without exposing the byte or the input.
    pub const fn nonzero_padding() -> Self {
        Self(Detail::NonzeroPadding)
    }

    /// Records a byte index that is not on a UTF-8 character boundary.
    pub const fn not_char_boundary(byte_index: usize) -> Self {
        Self(Detail::NotCharBoundary(byte_index))
    }

    /// Records invalid range bounds without inspecting or formatting the keys.
    pub const fn invalid_bounds() -> Self {
        Self(Detail::InvalidBounds)
    }

    /// Records only which required item was absent, not its identity.
    pub const fn missing(role: Role) -> Self {
        Self(Detail::Missing(role))
    }

    /// Records an inconsistent ordering discovered by the original operation.
    pub const fn inconsistent_order() -> Self {
        Self(Detail::InconsistentOrder)
    }

    /// Distinguishes strong and weak count overflow.
    pub const fn ref_count(error: RefCountError) -> Self {
        Self(Detail::RefCount(error))
    }

    /// Keeps both progress counters. `None` means the formatter itself failed;
    /// `Some` records the first reserve failure observed by the formatting sink.
    pub const fn format(
        original_bytes: usize,
        appended_bytes: usize,
        reserve: Option<ReserveError>,
    ) -> Self {
        Self(Detail::Format {
            original_bytes,
            appended_bytes,
            reserve,
        })
    }

    /// Records an external error in a domain documented by its implementer.
    pub const fn external(domain: u16, code: u16) -> Self {
        Self(Detail::External { domain, code })
    }
}

impl Display for PanicCause {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.0 {
            Detail::Reserve(error) => Display::fmt(&Reserve::new(error), f),
            Detail::Bounds { index, len, unit } => write!(
                f,
                "index-out-of-bounds index={index} len={len} unit={}",
                unit.name()
            ),
            Detail::ByteLength { expected, actual } => {
                write!(
                    f,
                    "byte-length-mismatch expected={expected} actual={actual}"
                )
            }
            Detail::NonzeroPadding => f.write_str("nonzero-padding"),
            Detail::NotCharBoundary(index) => write!(f, "not-char-boundary byte_index={index}"),
            Detail::InvalidBounds => f.write_str("invalid-bounds"),
            Detail::Missing(role) => write!(f, "missing-{}", role.name()),
            Detail::InconsistentOrder => f.write_str("inconsistent-order"),
            Detail::RefCount(RefCountError::StrongCountOverflow) => {
                f.write_str("strong-count-overflow")
            }
            Detail::RefCount(RefCountError::WeakCountOverflow) => {
                f.write_str("weak-count-overflow")
            }
            Detail::Format {
                original_bytes,
                appended_bytes,
                reserve,
            } => {
                match reserve {
                    Some(error) => write!(f, "format-reserve {}", Reserve::new(error))?,
                    None => f.write_str("formatter-error")?,
                }
                write!(
                    f,
                    " original_bytes={original_bytes} appended_bytes={appended_bytes}"
                )
            }
            Detail::External { domain, code } => write!(f, "external domain={domain} code={code}"),
        }
    }
}
