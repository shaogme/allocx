use core::{
    error::Error,
    fmt::{self, Display, Formatter},
};

use allocx_core::{BackendDomain, BudgetError};
use allocx_source::SourceError;

/// The platform-independent kind of page placement request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VmPlacementKind {
    /// Use the operating system's default memory policy.
    Default,
    /// Place pages on the node local to the CPU that faults them.
    LocalAtFault,
    /// Prefer one node while allowing operating-system fallback.
    Preferred,
    /// Restrict placement to a node mask.
    Bind,
    /// Interleave placement across a node mask.
    Interleave,
}

/// A VM placement request. Node masks use native `usize` words, with bit `n` selecting node `n`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VmPlacement<'nodes> {
    /// Do not install a non-default policy.
    Default,
    /// Use the node local to the CPU that first faults each page.
    LocalAtFault,
    /// Prefer the specified node.
    Preferred(usize),
    /// Restrict placement to the selected node mask.
    Bind(&'nodes [usize]),
    /// Interleave placement over the selected node mask.
    Interleave(&'nodes [usize]),
}

impl VmPlacement<'_> {
    /// Returns the platform-independent request category.
    pub const fn kind(self) -> VmPlacementKind {
        match self {
            Self::Default => VmPlacementKind::Default,
            Self::LocalAtFault => VmPlacementKind::LocalAtFault,
            Self::Preferred(_) => VmPlacementKind::Preferred,
            Self::Bind(_) => VmPlacementKind::Bind,
            Self::Interleave(_) => VmPlacementKind::Interleave,
        }
    }
}

/// The VM operation that failed, without exposing platform-specific error numbers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum VmOperation {
    /// Reserving virtual address space.
    Reserve,
    /// Making reserved pages accessible.
    Commit,
    /// Decommitting or discarding free pages.
    Decommit,
    /// Releasing an address reservation.
    Release,
    /// Installing a page placement policy.
    SetPlacement,
}

impl Display for VmOperation {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reserve => formatter.write_str("reservation"),
            Self::Commit => formatter.write_str("commit"),
            Self::Decommit => formatter.write_str("decommit"),
            Self::Release => formatter.write_str("release"),
            Self::SetPlacement => formatter.write_str("placement policy installation"),
        }
    }
}

impl VmOperation {
    /// Returns this operation's stable code when represented by SourceError::Backend.
    pub const fn source_error_code(self) -> i32 {
        match self {
            Self::Reserve => 1,
            Self::Commit => 2,
            Self::Decommit => 3,
            Self::Release => 4,
            Self::SetPlacement => 5,
        }
    }
}

/// The custom backend error domain used by VM source operation codes.
pub const VM_BACKEND_DOMAIN: BackendDomain = match BackendDomain::custom(128) {
    Some(domain) => domain,
    None => BackendDomain::UNKNOWN,
};

/// Why a VM placement request could not be installed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum VmPlacementError {
    /// The selected VM backend does not implement this policy's semantics.
    Unsupported,
    /// The node id or bit mask cannot be represented by the backend.
    InvalidNodeMask,
    /// Placement must be configured while all pages are inactive.
    SourceAlreadyUsed,
    /// The replacement reservation could not be admitted after releasing the old one.
    Budget(BudgetError),
    /// The backend failed to release or replace a rejected policy's mapping.
    Reset(VmOperation),
    /// The VM backend rejected the policy request.
    Backend,
}

impl Display for VmPlacementError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => formatter.write_str("VM placement policy is unsupported"),
            Self::InvalidNodeMask => formatter.write_str("VM placement node mask is invalid"),
            Self::SourceAlreadyUsed => {
                formatter.write_str("VM placement requires all pages to be inactive")
            }
            Self::Budget(error) => write!(formatter, "VM replacement budget failed: {error:?}"),
            Self::Reset(operation) => {
                write!(formatter, "VM placement reset failed during {operation}")
            }
            Self::Backend => formatter.write_str("VM placement backend rejected the policy"),
        }
    }
}

impl Error for VmPlacementError {}

impl VmPlacementError {
    /// Operation tag for backend diagnostics only. This does not classify the error.
    pub const fn source_error_code(self) -> i32 {
        match self {
            Self::Reset(operation) => operation.source_error_code(),
            _ => VmOperation::SetPlacement.source_error_code(),
        }
    }

    /// Preserves admission errors instead of representing them as failed OS calls.
    pub fn source_error(self) -> SourceError {
        match self {
            Self::Budget(reason) => SourceError::from(reason),
            Self::Unsupported | Self::InvalidNodeMask | Self::SourceAlreadyUsed => {
                SourceError::Unsupported
            }
            Self::Reset(_) | Self::Backend => SourceError::Backend {
                domain: VM_BACKEND_DOMAIN,
                code: self.source_error_code(),
            },
        }
    }
}

/// Why a diagnostic query could not observe one page's current node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum VmPlacementQueryError {
    /// This target has no supported page-placement query.
    Unsupported,
    /// The query backend failed or the page was not currently resident.
    Unavailable,
}

impl Display for VmPlacementQueryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => formatter.write_str("page placement query is unsupported"),
            Self::Unavailable => formatter.write_str("page placement is currently unavailable"),
        }
    }
}

impl Error for VmPlacementQueryError {}

/// The committed or leased state of one page in a caller-owned metadata table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum PageState {
    /// The page belongs to the reservation but is not committed by this source.
    ReservedFree,
    /// The page is accessible and available for an extent lease.
    CommittedFree,
    /// The page belongs to a live extent lease.
    Leased,
    /// Activation or discard is unconfirmed. Neither leasing nor purging is permitted.
    Quarantined,
}

/// A fixed-size reason a virtual memory operation could not complete.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum VmError {
    /// The requested reservation is zero, overflows page rounding, or exceeds object limits.
    InvalidReservationSize,
    /// The operating system reported a page size that cannot be represented safely.
    InvalidPageSize,
    /// The caller's page table is smaller than the rounded reservation.
    MetadataTooSmall {
        /// Page entries required for the reservation.
        required_pages: usize,
        /// Page entries supplied by the caller.
        available_pages: usize,
    },
    /// Admission refused before reserving the mapping.
    Budget(BudgetError),
    /// A platform operation failed without exposing OS error codes.
    Backend(VmOperation),
    /// The reservation still contains live extent leases.
    ActiveLeases(usize),
}

impl Display for VmError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidReservationSize => formatter.write_str("VM reservation size is invalid"),
            Self::InvalidPageSize => formatter.write_str("VM page size is invalid"),
            Self::MetadataTooSmall {
                required_pages,
                available_pages,
            } => write!(
                formatter,
                "VM metadata has {available_pages} pages but {required_pages} are required"
            ),
            Self::Budget(error) => write!(formatter, "VM admission failed: {error:?}"),
            Self::Backend(operation) => write!(formatter, "VM backend {operation} failed"),
            Self::ActiveLeases(count) => {
                write!(formatter, "VM reservation has {count} live leases")
            }
        }
    }
}

impl Error for VmError {}

/// A failed acquisition. Only newly attempted pages contribute to the progress fields.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ActivationError {
    /// The ordinary extent-source error, preserving the backend domain and operation.
    error: SourceError,
    /// More precise details for a pre-activation refusal, if any.
    budget: Option<BudgetError>,
    /// Additional committed-free bytes left reusable in the source.
    confirmed_bytes: usize,
    /// Additional bytes isolated because the activation result is unknown.
    quarantined_bytes: usize,
}

impl ActivationError {
    pub(crate) const fn new(error: SourceError) -> Self {
        Self {
            error,
            budget: None,
            confirmed_bytes: 0,
            quarantined_bytes: 0,
        }
    }

    pub(crate) fn denied(budget: BudgetError) -> Self {
        Self {
            budget: Some(budget),
            ..Self::new(SourceError::from(budget))
        }
    }

    pub(crate) const fn backend(confirmed_bytes: usize, quarantined_bytes: usize) -> Self {
        Self {
            confirmed_bytes,
            quarantined_bytes,
            ..Self::new(SourceError::Backend {
                domain: VM_BACKEND_DOMAIN,
                code: VmOperation::Commit.source_error_code(),
            })
        }
    }

    /// Error offered through the ordinary extent-source interface.
    pub const fn error(self) -> SourceError {
        self.error
    }

    /// Admission details when the budget refused activation.
    pub const fn budget(self) -> Option<BudgetError> {
        self.budget
    }

    /// Additional confirmed committed-free bytes from this operation.
    pub const fn confirmed_bytes(self) -> usize {
        self.confirmed_bytes
    }

    /// Newly isolated bytes from this operation.
    pub const fn quarantined_bytes(self) -> usize {
        self.quarantined_bytes
    }
}

impl Display for ActivationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} after activating {} bytes ({} bytes newly quarantined)",
            self.error, self.confirmed_bytes, self.quarantined_bytes
        )
    }
}

impl Error for ActivationError {}

/// Bounds in logical source bytes, never operating-system commit charge or RSS.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CommitBounds {
    known_active_bytes: usize,
    quarantined_bytes: usize,
}

impl CommitBounds {
    pub(crate) const fn new(known_active_bytes: usize, quarantined_bytes: usize) -> Self {
        Self {
            known_active_bytes,
            quarantined_bytes,
        }
    }

    /// Confirmed leased and committed-free bytes.
    pub const fn known_active_bytes(self) -> usize {
        self.known_active_bytes
    }

    /// Isolated pages that may or may not be active.
    pub const fn quarantined_bytes(self) -> usize {
        self.quarantined_bytes
    }

    /// Confirmed and quarantined pages are disjoint subsets of one reservation.
    pub const fn committed_upper_bytes(self) -> usize {
        self.known_active_bytes + self.quarantined_bytes
    }

    /// Exact size only when no page's activation status is uncertain.
    pub const fn exact(self) -> Option<usize> {
        if self.quarantined_bytes == 0 {
            Some(self.known_active_bytes)
        } else {
            None
        }
    }
}

/// The result of one explicit free-page decommit pass.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReclaimReport {
    bytes_decommitted: usize,
    bounds: CommitBounds,
}

impl ReclaimReport {
    pub(crate) const fn new(bytes_decommitted: usize, bounds: CommitBounds) -> Self {
        Self {
            bytes_decommitted,
            bounds,
        }
    }

    /// Returns bytes accepted by the backend for decommit or discard.
    pub const fn bytes_decommitted(self) -> usize {
        self.bytes_decommitted
    }

    /// Returns the exact remaining committed count only if every effect is known.
    pub const fn committed_bytes_remaining(self) -> Option<usize> {
        self.bounds.exact()
    }

    /// Committed and isolated bytes remaining in the entire source after this pass.
    pub const fn commit_bounds(self) -> CommitBounds {
        self.bounds
    }
}

/// A decommit failure together with completed work and remaining activation bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReclaimError {
    completed: ReclaimReport,
    error: VmError,
    quarantined_bytes: usize,
}

impl ReclaimError {
    pub(crate) const fn decommit(completed: ReclaimReport, quarantined_bytes: usize) -> Self {
        Self {
            completed,
            error: VmError::Backend(VmOperation::Decommit),
            quarantined_bytes,
        }
    }

    /// Returns progress completed before the backend failure.
    pub const fn completed(self) -> ReclaimReport {
        self.completed
    }

    /// Additional bytes isolated during just this pass.
    pub const fn quarantined_bytes(self) -> usize {
        self.quarantined_bytes
    }

    /// Returns the fixed backend failure.
    pub const fn error(self) -> VmError {
        self.error
    }
}

impl Display for ReclaimError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} after decommitting {} bytes ({} bytes newly quarantined)",
            self.error, self.completed.bytes_decommitted, self.quarantined_bytes
        )
    }
}

impl Error for ReclaimError {}
