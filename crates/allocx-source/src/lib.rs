//! Contracts and error types for sources that lend byte extents to allocators.
//! Sources retain ownership of their backing regions and must receive each extent back exactly once.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

mod bounded;

pub use bounded::{BoundedExtentSource, BudgetedExtents, ExtentOffer};

use core::{
    error::Error,
    fmt::{self, Display, Formatter},
    ptr::NonNull,
};

use allocx_core::{AllocError, AllocRequest, BackendDomain, BudgetError};

/// A fixed-size reason that an extent source could not provide a range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SourceError {
    /// The source has no range available for this request.
    Exhausted,
    /// The source cannot provide the requested layout.
    Unsupported,
    /// An explicit resource limit refused the request before acquisition.
    QuotaExceeded,
    /// The source's bounded bookkeeping storage is unavailable.
    MetadataExhausted,
    /// A source or account invariant failed. Not an exhaustion retry.
    CorruptState,
    /// A backend-specific finite error code.
    Backend {
        /// A backend-defined finite error code.
        code: i32,
        /// The namespace in which `code` is defined.
        domain: BackendDomain,
    },
}

impl Display for SourceError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exhausted => formatter.write_str("extent source exhausted"),
            Self::Unsupported => formatter.write_str("extent layout unsupported"),
            Self::QuotaExceeded => formatter.write_str("extent budget exceeded"),
            Self::MetadataExhausted => formatter.write_str("extent metadata exhausted"),
            Self::CorruptState => formatter.write_str("extent source state inconsistent"),
            Self::Backend { domain, code } => write!(
                formatter,
                "extent backend error in domain {} with code {code}",
                domain.value()
            ),
        }
    }
}

impl Error for SourceError {}

impl From<BudgetError> for SourceError {
    fn from(error: BudgetError) -> Self {
        match error {
            BudgetError::Closed | BudgetError::Limit { .. } => Self::QuotaExceeded,
            BudgetError::MetadataExhausted => Self::MetadataExhausted,
            BudgetError::UnsupportedCoverage => Self::Unsupported,
            BudgetError::CorruptState => Self::CorruptState,
        }
    }
}

/// Why an extent's raw parts do not describe a valid representable range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ExtentError {
    /// The range is empty or exceeds Rust's maximum object size.
    InvalidLength,
    /// The alignment is not a power of two or the base is not aligned.
    InvalidAlignment,
}

impl Display for ExtentError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength => formatter.write_str("extent length is invalid"),
            Self::InvalidAlignment => formatter.write_str("extent alignment is invalid"),
        }
    }
}

impl Error for ExtentError {}

/// A unique owner value for a stable, writable byte range supplied by an extent source.
pub struct Extent {
    base: NonNull<u8>,
    len: usize,
    align: usize,
}

impl Extent {
    /// Constructs an extent from a range whose validity is guaranteed by the caller.
    ///
    /// # Safety
    /// `len` must be non-zero and at most `isize::MAX`; `align` must be a power of two; `base`
    /// must satisfy `align`; and `[base, base + len)` must remain writable, contiguous, stable,
    /// and valid with its original provenance until the extent is returned or its source ends
    /// (C1–C3, C7, C11).
    pub unsafe fn from_raw_parts(
        base: NonNull<u8>,
        len: usize,
        align: usize,
    ) -> Result<Self, ExtentError> {
        if len == 0 || len > isize::MAX as usize {
            return Err(ExtentError::InvalidLength);
        }
        if !align.is_power_of_two() || base.as_ptr().align_offset(align) != 0 {
            return Err(ExtentError::InvalidAlignment);
        }
        Ok(Self { base, len, align })
    }

    /// Returns the first byte of this extent.
    pub const fn base(&self) -> NonNull<u8> {
        self.base
    }

    /// Returns the number of bytes in this extent.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Reports whether this extent is empty; valid extents are always non-empty.
    pub const fn is_empty(&self) -> bool {
        false
    }

    /// Returns the alignment guaranteed for the extent base.
    pub const fn align(&self) -> usize {
        self.align
    }
}

/// Supplies and reclaims unique stable byte extents for an allocation engine.
///
/// # Safety
/// Implementations must ensure that each successful extent is valid for its full owner lifetime,
/// remains at the same address when the source is moved, belongs to this source, is not reused
/// while leased, and is returned at most once. A failed acquisition must not change any existing
/// lease or transfer an extent (C1–C4, C7, C10, C11).
pub unsafe trait ExtentSource {
    /// Acquires a stable extent large and aligned enough for `request`.
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError>;

    /// Returns an extent previously acquired from this source.
    ///
    /// # Safety
    /// `extent` must be the unique, still-live extent acquired from this source, and no derived
    /// allocation may remain live within it. The implementation must not unwind or allocate
    /// while reclaiming it (C5–C6, C10–C11).
    unsafe fn release_extent(&mut self, extent: Extent);
}

/// Optional source maintenance, separate from returning an extent to its owner.
///
/// # Safety
/// Reclamation must never invalidate or change leased storage, including on
/// partial failure. Reports count only backend-accepted operations, not RSS.
pub unsafe trait ReclaimFree: ExtentSource {
    /// Source-specific completed work.
    type Report;
    /// Failure including any completed work.
    type Error;

    /// Reclaims at most the requested target rounded to the backend granularity.
    fn try_reclaim_free(&mut self, target: usize) -> Result<Self::Report, Self::Error>;
}

/// Optional bounded maintenance, independent of both trimming and full reclamation.
///
/// # Safety
/// Every step, even on partial failure, must leave all live leases unchanged.
/// A step never transfers ownership of an extent or grants access to its bytes.
pub unsafe trait PurgeStep: ExtentSource {
    /// Source-specific bounds on backend work and metadata inspection.
    type Limits;
    /// Progress, including why the step stopped.
    type Report;
    /// Reports any progress completed before failure.
    type Error;

    /// Applies an explicit maintenance step without first trimming the engine.
    fn try_purge_step(&mut self, limits: Self::Limits) -> Result<Self::Report, Self::Error>;
}

impl SourceError {
    /// Preserves the backend namespace when adapting an acquisition failure.
    pub const fn alloc_error(self) -> AllocError {
        match self {
            Self::Exhausted => AllocError::exhausted(),
            Self::Unsupported => AllocError::unsupported_layout(),
            Self::QuotaExceeded => AllocError::quota_exceeded(),
            Self::MetadataExhausted => AllocError::metadata_exhausted(),
            Self::CorruptState => AllocError::corrupt_state(),
            Self::Backend { domain, code } => AllocError::backend(domain, code),
        }
    }
}

/// Consumption of a bounded engine without allocating space for a large error.
#[must_use]
pub enum SourceOutcome<S, A> {
    /// All leases were returned; the caller owns the source again.
    Released(S),
    /// The domain still owns leases. Keep the engine to finish releasing them.
    Busy(A),
}
