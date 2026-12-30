#[cfg(feature = "panic-report")]
use crate::panic_report::{DescribePanic, PanicCause};

use core::{
    error::Error,
    fmt::{self, Display, Formatter},
    write,
};

/// Why a layout cannot be represented as an allocation request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum AllocRequestError {
    /// The layout has a size of zero; zero-sized values do not use byte allocators.
    ZeroSize,
}

impl Display for AllocRequestError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroSize => formatter.write_str("allocation request size must be non-zero"),
        }
    }
}

impl Error for AllocRequestError {}

/// A broad diagnostic category for an allocation failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum AllocErrorKind {
    /// Currently available storage cannot satisfy the request.
    Exhausted,
    /// The valid layout is outside the allocator's supported size or alignment range.
    UnsupportedLayout,
    /// An explicit allocator policy limit rejected the operation.
    QuotaExceeded,
    /// Bookkeeping storage required by the operation is unavailable.
    MetadataExhausted,
    /// A non-blocking operation could not proceed and made no allocation-state changes.
    WouldBlock,
    /// Internal state is inconsistent and the operation cannot safely continue.
    CorruptState,
    /// A backend-specific error without pointer, payload, or unbounded text data.
    Backend,
}

impl Display for AllocErrorKind {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exhausted => formatter.write_str("exhausted"),
            Self::UnsupportedLayout => formatter.write_str("unsupported layout"),
            Self::QuotaExceeded => formatter.write_str("quota exceeded"),
            Self::MetadataExhausted => formatter.write_str("metadata exhausted"),
            Self::WouldBlock => formatter.write_str("would block"),
            Self::CorruptState => formatter.write_str("corrupt state"),
            Self::Backend => formatter.write_str("backend error"),
        }
    }
}

/// A fixed set of allocation error categories observed in an error summary.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ErrorFlags(u16);

impl ErrorFlags {
    /// The summary contains an `Exhausted` error.
    pub const fn exhausted() -> Self {
        Self(1 << 0)
    }

    /// The summary contains an `UnsupportedLayout` error.
    pub const fn unsupported_layout() -> Self {
        Self(1 << 1)
    }

    /// The summary contains a `QuotaExceeded` error.
    pub const fn quota_exceeded() -> Self {
        Self(1 << 2)
    }

    /// The summary contains a `MetadataExhausted` error.
    pub const fn metadata_exhausted() -> Self {
        Self(1 << 3)
    }

    /// The summary contains a `WouldBlock` error.
    pub const fn would_block() -> Self {
        Self(1 << 4)
    }

    /// The summary contains a `CorruptState` error.
    pub const fn corrupt_state() -> Self {
        Self(1 << 5)
    }

    /// The summary contains a backend error.
    pub const fn backend() -> Self {
        Self(1 << 6)
    }

    /// Returns whether every category in `other` is present in this set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Combines two category sets.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the category bits. Their numeric values are not a stable ABI.
    pub const fn bits(self) -> u16 {
        self.0
    }
}

impl AllocErrorKind {
    pub(crate) const fn flag(self) -> ErrorFlags {
        match self {
            Self::Exhausted => ErrorFlags::exhausted(),
            Self::UnsupportedLayout => ErrorFlags::unsupported_layout(),
            Self::QuotaExceeded => ErrorFlags::quota_exceeded(),
            Self::MetadataExhausted => ErrorFlags::metadata_exhausted(),
            Self::WouldBlock => ErrorFlags::would_block(),
            Self::CorruptState => ErrorFlags::corrupt_state(),
            Self::Backend => ErrorFlags::backend(),
        }
    }
}

/// Identifies the namespace used by a backend error code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BackendDomain(u8);

impl BackendDomain {
    /// An adapter could not identify the backend code namespace.
    pub const fn unknown() -> Self {
        Self(0)
    }

    /// POSIX `errno` namespace.
    pub const fn posix_errno() -> Self {
        Self(1)
    }

    /// Windows last-error namespace.
    pub const fn windows_last_error() -> Self {
        Self(2)
    }

    /// WASI errno namespace.
    pub const fn wasi_errno() -> Self {
        Self(3)
    }

    /// Creates a project-defined domain in the reserved custom range.
    pub const fn custom(value: u8) -> Option<Self> {
        if value >= 128 {
            Some(Self(value))
        } else {
            None
        }
    }

    /// Returns the raw domain identifier.
    pub const fn value(self) -> u8 {
        self.0
    }
}

/// A backend error code paired with its namespace.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BackendError {
    domain: BackendDomain,
    code: i32,
}

impl BackendError {
    /// Creates a backend error with an explicit code namespace.
    pub const fn new(domain: BackendDomain, code: i32) -> Self {
        Self { domain, code }
    }

    /// Returns the code namespace.
    pub const fn domain(self) -> BackendDomain {
        self.domain
    }

    /// Returns the finite backend error code.
    pub const fn code(self) -> i32 {
        self.code
    }
}

/// One retained cause in an allocation error summary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ErrorCause {
    kind: AllocErrorKind,
    backend: Option<BackendError>,
}

impl ErrorCause {
    const fn new(kind: AllocErrorKind, backend: Option<BackendError>) -> Self {
        Self { kind, backend }
    }

    /// Returns this cause's diagnostic category.
    pub const fn kind(self) -> AllocErrorKind {
        self.kind
    }

    /// Returns the backend domain and code for a backend cause.
    pub const fn backend(self) -> Option<BackendError> {
        self.backend
    }
}

impl Display for ErrorCause {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self.backend {
            Some(backend) => write!(
                formatter,
                "{} (domain {}, code {})",
                self.kind,
                backend.domain.value(),
                backend.code
            ),
            None => Display::fmt(&self.kind, formatter),
        }
    }
}

/// A fixed-size summary of one or more allocation failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct AllocError {
    first: ErrorCause,
    final_cause: ErrorCause,
    flags: ErrorFlags,
    failure_count: u16,
    context_truncated: bool,
}

impl AllocError {
    const fn direct(cause: ErrorCause) -> Self {
        Self {
            first: cause,
            final_cause: cause,
            flags: cause.kind.flag(),
            failure_count: 1,
            context_truncated: false,
        }
    }

    /// Creates an `Exhausted` allocation error.
    pub const fn exhausted() -> Self {
        Self::direct(ErrorCause::new(AllocErrorKind::Exhausted, None))
    }

    /// Creates an `UnsupportedLayout` allocation error.
    pub const fn unsupported_layout() -> Self {
        Self::direct(ErrorCause::new(AllocErrorKind::UnsupportedLayout, None))
    }

    /// Creates a `QuotaExceeded` allocation error.
    pub const fn quota_exceeded() -> Self {
        Self::direct(ErrorCause::new(AllocErrorKind::QuotaExceeded, None))
    }

    /// Creates a `MetadataExhausted` allocation error.
    pub const fn metadata_exhausted() -> Self {
        Self::direct(ErrorCause::new(AllocErrorKind::MetadataExhausted, None))
    }

    /// Creates a `WouldBlock` allocation error.
    pub const fn would_block() -> Self {
        Self::direct(ErrorCause::new(AllocErrorKind::WouldBlock, None))
    }

    /// Creates a `CorruptState` allocation error.
    pub const fn corrupt_state() -> Self {
        Self::direct(ErrorCause::new(AllocErrorKind::CorruptState, None))
    }

    /// Creates a backend allocation error with an explicit domain and code.
    pub const fn backend(domain: BackendDomain, code: i32) -> Self {
        Self::direct(ErrorCause::new(
            AllocErrorKind::Backend,
            Some(BackendError::new(domain, code)),
        ))
    }

    /// Returns the final failure category, preserving the prior last-error behavior.
    pub const fn kind(self) -> AllocErrorKind {
        self.final_cause.kind
    }

    /// Returns the set of categories represented in this summary.
    pub const fn flags(self) -> ErrorFlags {
        self.flags
    }

    /// Returns the earliest retained failure cause.
    pub const fn first_cause(self) -> ErrorCause {
        self.first
    }

    /// Returns the latest retained failure cause.
    pub const fn final_cause(self) -> ErrorCause {
        self.final_cause
    }

    /// Returns the saturated number of failure causes represented by this summary.
    pub const fn failure_count(self) -> u16 {
        self.failure_count
    }

    /// Returns whether intermediate cause information was omitted or the count saturated.
    pub const fn context_truncated(self) -> bool {
        self.context_truncated
    }

    /// Adds an earlier error to this later error while retaining bounded context.
    pub const fn with_prior(self, earlier: Self) -> Self {
        let (sum, overflowed) = self.failure_count.overflowing_add(earlier.failure_count);
        let failure_count = if overflowed { u16::MAX } else { sum };
        Self {
            first: earlier.first,
            final_cause: self.final_cause,
            flags: self.flags.union(earlier.flags),
            failure_count,
            context_truncated: self.context_truncated
                || earlier.context_truncated
                || failure_count > 2
                || overflowed,
        }
    }
}

impl Display for AllocError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "allocation error {} (first: {}; final: {}; failures: {}; context truncated: {})",
            self.kind(),
            self.first,
            self.final_cause,
            self.failure_count,
            self.context_truncated
        )
    }
}

impl Error for AllocError {}

/// An error for typed capacity operations that can overflow or fail allocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ReserveError {
    /// The requested element count or byte layout cannot be represented.
    CapacityOverflow,
    /// A valid element request exceeds the ceiling selected for this issuance.
    GrantCeilingTooSmall {
        /// Byte size of the valid layout selected by the growth policy.
        requested_bytes: usize,
        /// Selected maximum authorization, insufficient for this layout.
        max_bytes: usize,
    },
    /// The byte allocation failed.
    Alloc(AllocError),
}

impl From<AllocError> for ReserveError {
    fn from(error: AllocError) -> Self {
        Self::Alloc(error)
    }
}

impl Display for ReserveError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::CapacityOverflow => formatter.write_str("requested capacity overflowed"),
            Self::GrantCeilingTooSmall {
                requested_bytes,
                max_bytes,
            } => write!(
                formatter,
                "requested {requested_bytes} bytes exceed the grant ceiling of {max_bytes} bytes"
            ),
            Self::Alloc(error) => Display::fmt(error, formatter),
        }
    }
}

impl Error for ReserveError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Alloc(error) => Some(error),
            Self::CapacityOverflow | Self::GrantCeilingTooSmall { .. } => None,
        }
    }
}

#[cfg(test)]
#[test]
fn failure_count_saturation_marks_the_context_truncated() {
    let mut earlier = AllocError::exhausted();
    earlier.failure_count = u16::MAX;
    let summary = AllocError::unsupported_layout().with_prior(earlier);
    assert_eq!(summary.failure_count(), u16::MAX);
    assert!(summary.context_truncated());
}

#[cfg(feature = "panic-report")]
impl DescribePanic for ReserveError {
    fn panic_cause(&self) -> PanicCause {
        PanicCause::reserve(*self)
    }
}

#[cfg(feature = "panic-report")]
impl DescribePanic for AllocError {
    fn panic_cause(&self) -> PanicCause {
        PanicCause::reserve(ReserveError::Alloc(*self))
    }
}
