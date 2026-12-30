use core::{
    alloc::Layout,
    error::Error,
    fmt::{self, Display, Formatter},
};

use crate::hosted::{
    backend::{NativeBackend, VmBackend},
    pages::{PageLayout, PageLayoutError, VmMode},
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
    /// Restoring an uncertain page to a known writable state.
    Repair,
}

impl Display for VmOperation {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reserve => formatter.write_str("reservation"),
            Self::Commit => formatter.write_str("commit"),
            Self::Decommit => formatter.write_str("decommit"),
            Self::Release => formatter.write_str("release"),
            Self::SetPlacement => formatter.write_str("placement policy installation"),
            Self::Repair => formatter.write_str("repair"),
        }
    }
}

impl VmOperation {
    /// Error namespace used for backend operation codes.
    pub const fn backend_domain() -> BackendDomain {
        match BackendDomain::custom(128) {
            Some(domain) => domain,
            None => BackendDomain::unknown(),
        }
    }

    /// Returns this operation's stable code when represented by SourceError::Backend.
    pub const fn source_error_code(self) -> i32 {
        match self {
            Self::Reserve => 1,
            Self::Commit => 2,
            Self::Decommit => 3,
            Self::Release => 4,
            Self::SetPlacement => 5,
            Self::Repair => 6,
        }
    }
}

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
                domain: VmOperation::backend_domain(),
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
    /// A platform operation failed without exposing OS error codes.
    Backend(VmOperation),
    /// The reservation still contains live extent leases.
    ActiveLeases(usize),
    /// A caller-selected batch, range or water mark is invalid.
    InvalidOptions,
    /// Invalid, insufficient or misaligned page-index storage.
    Layout(PageLayoutError),
    /// The budget rejected admission before the backend operation.
    Budget(BudgetError),
    /// The old address may no longer belong to this reservation. Never unmap it again.
    OwnershipLost,
    /// The mapping is absent, closed or poisoned.
    Unavailable,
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
            Self::InvalidOptions => formatter.write_str("VM options or range invalid"),
            Self::Layout(error) => Display::fmt(error, formatter),
            Self::Budget(reason) => write!(formatter, "VM budget admission failed: {reason:?}"),
            Self::OwnershipLost => formatter.write_str("VM reservation ownership uncertain"),
            Self::Unavailable => formatter.write_str("VM reservation unavailable"),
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
                domain: VmOperation::backend_domain(),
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

/// Logical activation bounds, in bytes. Neither bound describes resident memory.
#[derive(Debug, Default, Clone, Copy, Eq, PartialEq)]
pub struct CommitBounds {
    /// Confirmed writable pages (including all leases).
    lower: usize,
    /// Also counts uncertain pages until recovery or confirmed release.
    upper: usize,
}

impl CommitBounds {
    pub(super) const fn new(lower: usize, upper: usize) -> Self {
        debug_assert!(lower <= upper);
        Self { lower, upper }
    }

    /// Confirmed activation; excludes uncertain pages and mappings.
    pub const fn known_active_bytes(self) -> usize {
        self.lower
    }

    /// Conservative upper bound on activation.
    pub const fn committed_upper_bytes(self) -> usize {
        self.upper
    }

    /// Activation not currently confirmed.
    pub const fn quarantined_bytes(self) -> usize {
        self.upper.saturating_sub(self.lower)
    }

    /// Exact activation when both bounds agree.
    pub const fn exact(self) -> Option<usize> {
        if self.lower == self.upper {
            Some(self.lower)
        } else {
            None
        }
    }
}

/// The last failed activation, discard or repair. Indices are reservation-relative.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct BatchFailure {
    /// Operation that stopped.
    pub operation: VmOperation,
    /// First page of the failed batch.
    pub start: usize,
    /// Width of the failed batch.
    pub attempted_pages: usize,
    /// Total confirmed progress of this operation, including any proven prefix.
    pub completed_pages: usize,
    /// Uncertain pages of this batch, excluding any untouched suffix.
    pub uncertain_pages: usize,
    /// Possible activation after the operation.
    pub bounds: CommitBounds,
}

/// The result of one explicit free-page decommit pass.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReclaimReport {
    bytes_decommitted: usize,
    bounds: CommitBounds,
    calls: usize,
    ownership_lost: bool,
}

impl ReclaimReport {
    pub(super) fn new(bytes_decommitted: usize, bounds: CommitBounds, calls: usize) -> Self {
        Self {
            bytes_decommitted,
            bounds,
            calls,
            ownership_lost: false,
        }
    }

    pub(super) fn lost(bounds: CommitBounds) -> Self {
        Self {
            ownership_lost: true,
            ..Self::new(0, bounds, 0)
        }
    }

    /// Returns bytes accepted by the backend for discard, not physical RSS reduction.
    pub const fn bytes_decommitted(self) -> usize {
        self.bytes_decommitted
    }

    /// Exact activation including live leases, or None while any page is uncertain.
    pub fn committed_bytes_remaining(self) -> Option<usize> {
        (!self.ownership_lost && self.bounds.lower == self.bounds.upper)
            .then_some(self.bounds.lower)
    }

    /// Lower and upper activation bounds after this pass.
    pub const fn commit_bounds(self) -> CommitBounds {
        self.bounds
    }

    /// Backend attempts including a possible final failure.
    pub const fn backend_calls(self) -> usize {
        self.calls
    }
}

/// A failure with confirmed progress and conservative remaining bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReclaimError {
    completed: ReclaimReport,
    error: VmError,
    quarantined_bytes: usize,
}

impl ReclaimError {
    pub(super) fn new(completed: ReclaimReport, error: VmError) -> Self {
        Self {
            completed,
            error,
            quarantined_bytes: 0,
        }
    }

    pub(super) const fn with_quarantine(mut self, bytes: usize) -> Self {
        self.quarantined_bytes = bytes;
        self
    }

    /// Additional bytes isolated by the failed batch.
    pub const fn quarantined_bytes(self) -> usize {
        self.quarantined_bytes
    }

    /// Returns confirmed work, never the length of an uncertain range.
    pub const fn completed(self) -> ReclaimReport {
        self.completed
    }

    /// Why reclamation stopped.
    pub const fn error(self) -> VmError {
        self.error
    }
}

impl Display for ReclaimError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} after decommitting {} bytes",
            self.error, self.completed.bytes_decommitted
        )
    }
}

impl Error for ReclaimError {}

/// Controls *explicit* purge steps. There is no background work on any policy.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PurgePolicy {
    /// No retention floor or automatic due flag.
    #[default]
    Manual,
    /// Crossing high schedules work; reaching low clears it.
    Watermarks {
        /// Retain at least this many committed-free pages during a step.
        low: usize,
        /// Start maintenance at this many committed-free pages.
        high: usize,
    },
}

/// Options shared by flat and indexed reservations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VmOptions {
    /// Maximum span in pages of a single backend transition. Must be nonzero.
    max_batch_pages: usize,
    /// Retention policy for explicitly scheduled steps.
    purge: PurgePolicy,
}

impl VmOptions {
    /// Sets the upper span of one backend call. A plan rejects zero.
    pub const fn with_max_batch_pages(mut self, pages: usize) -> Self {
        self.max_batch_pages = pages;
        self
    }

    /// Sets the explicit maintenance policy. The plan checks its watermarks.
    pub const fn with_purge(mut self, policy: PurgePolicy) -> Self {
        self.purge = policy;
        self
    }

    /// Configured maximum span in pages of a single backend transition.
    pub const fn max_batch_pages(self) -> usize {
        self.max_batch_pages
    }

    /// Configured policy for explicitly scheduled maintenance.
    pub const fn purge(self) -> PurgePolicy {
        self.purge
    }
}

impl Default for VmOptions {
    fn default() -> Self {
        Self {
            max_batch_pages: 256,
            purge: PurgePolicy::Manual,
        }
    }
}

/// Checked geometry computed before reserving virtual address space.
#[derive(Clone, Copy, Debug)]
pub struct VmPlan {
    page_size: usize,
    len: usize,
    layout: PageLayout,
    options: VmOptions,
}

impl VmPlan {
    /// Plans a reservation without special high-alignment index columns.
    pub fn try_new(bytes: usize, mode: VmMode, options: VmOptions) -> Result<Self, VmError> {
        Self::plan(NativeBackend::instance(), bytes, mode, options, &[])
    }

    /// Plans a runs index with up to two additional alignment columns (bytes).
    pub fn try_aligned(
        bytes: usize,
        options: VmOptions,
        alignments: &[usize],
    ) -> Result<Self, VmError> {
        Self::plan(
            NativeBackend::instance(),
            bytes,
            VmMode::Runs,
            options,
            alignments,
        )
    }

    pub(super) fn plan(
        backend: &dyn VmBackend,
        bytes: usize,
        mode: VmMode,
        options: VmOptions,
        alignments: &[usize],
    ) -> Result<Self, VmError> {
        let page_size = backend
            .page_size()
            .filter(|p| p.is_power_of_two())
            .ok_or(VmError::InvalidPageSize)?;
        let n = bytes.div_ceil(page_size);
        let len = n
            .checked_mul(page_size)
            .filter(|len| *len > 0 && *len <= isize::MAX as usize)
            .ok_or(VmError::InvalidReservationSize)?;
        if options.max_batch_pages == 0
            || matches!(options.purge,PurgePolicy::Watermarks {low,high} if low>=high||high>n)
        {
            return Err(VmError::InvalidOptions);
        }
        let layout =
            PageLayout::try_new(n, page_size, mode, alignments).map_err(VmError::Layout)?;
        Ok(Self {
            page_size,
            len,
            layout,
            options,
        })
    }

    /// Native page size used for planning. Rechecked at construction.
    pub const fn page_size(&self) -> usize {
        self.page_size
    }

    /// Number of base pages in this reservation.
    pub const fn page_count(&self) -> usize {
        self.len / self.page_size
    }

    /// Page-rounded virtual mapping length.
    pub const fn reserved_len(&self) -> usize {
        self.len
    }

    /// Exact minimum size and alignment of caller storage.
    pub fn metadata_layout(&self) -> Layout {
        self.layout.layout()
    }

    /// Per-column metadata offsets and tree configuration.
    pub const fn page_layout(&self) -> PageLayout {
        self.layout
    }

    /// Batch and policy settings.
    pub const fn options(&self) -> VmOptions {
        self.options
    }
}

/// Hard ceilings for one explicit maintenance operation. Any zero limit disables work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PurgeLimits {
    /// Maximum pages submitted, including a partially failed final batch.
    pub max_pages: usize,
    /// Maximum backend calls.
    pub max_calls: usize,
    /// Maximum basic search units (pages on Flat, leaf words otherwise).
    pub max_checks: usize,
}

/// Why the maintenance pass stopped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StepStop {
    /// Reached the requested page target.
    TargetMet,
    /// Watermark policy is idle.
    NotDue,
    /// Reached the retention floor.
    BelowLow,
    /// No additional eligible pages within the range.
    NoEligible,
    /// A work limit prevented further progress.
    BudgetExhausted,
    /// The backend could not confirm an entire batch.
    BackendFailure,
    /// The request or mapping was unusable.
    Unavailable,
}

/// Bounded step progress. Index refresh work is additional to search units.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaintenanceReport {
    /// Why this step stopped.
    pub stop: StepStop,
    /// Search units inspected. Locating and extending in the initial unit
    /// count together; revisiting the same unit in another batch counts again.
    pub checked_units: usize,
    /// Backend calls attempted.
    pub calls: usize,
    /// Confirmed pages discarded (purge) or restored to RW (repair).
    pub completed_pages: usize,
    /// First page to consider next; may equal the end of a repair range.
    pub next_page: usize,
    /// Committed-free pages after this pass.
    pub committed_free_pages: usize,
    /// Uncertain pages after this pass.
    pub quarantined_pages: usize,
}

/// Failure preserves diagnostic and confirmed progress.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaintenanceError {
    /// The failure, independent of platform error numbers.
    error: VmError,
    /// Progress up to the stopping point.
    completed: MaintenanceReport,
}

impl MaintenanceError {
    pub(super) const fn new(error: VmError, completed: MaintenanceReport) -> Self {
        Self { error, completed }
    }

    /// The failure, independent of platform error numbers.
    pub const fn error(self) -> VmError {
        self.error
    }

    /// Returns the progress up to the stopping point.
    pub const fn completed(self) -> MaintenanceReport {
        self.completed
    }
}

impl Display for MaintenanceError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.error, f)
    }
}

impl Error for MaintenanceError {}

/// Cumulative backend work. Logical occupancy and live lease counts are exact
/// regardless of whether diagnostics are enabled or counters saturate.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
pub struct VmActivity {
    /// Commit calls for new leases (not repairs).
    pub commits: usize,
    /// Discard calls (both kinds of maintenance).
    pub decommits: usize,
    /// Explicit attempts to reactivate isolated storage.
    pub repairs: usize,
    /// Total backend batches that reported an error.
    pub failures: usize,
    /// Pages newly isolated after an uncertain transition.
    pub isolated: usize,
    /// Confirmed recoveries from Q to C.
    pub repaired: usize,
    /// Attempted batch counts by width: 1, 2..=16, 17..=256, 257+ pages.
    pub widths: [usize; 4],
    /// Maximum observed committed-free pages at a published boundary.
    pub peak_free: usize,
    /// Maximum simultaneous isolated pages.
    pub peak_quarantined: usize,
    /// A cumulative diagnostic counter could not be incremented exactly.
    pub saturated: bool,
}

#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(super) struct Activity(VmActivity, u16);

#[cfg(feature = "diagnostics")]
impl Activity {
    pub(super) const fn snapshot(&self) -> VmActivity {
        self.0
    }

    #[cfg(feature = "inspect-ext")]
    pub(super) fn exceeded(&self, bit: usize) -> bool {
        self.1 & (1u16 << bit) != 0
    }

    fn add(counter: &mut usize, n: usize, saturated: &mut bool, mask: &mut u16, bit: usize) {
        if counter.checked_add(n).is_none() {
            *saturated = true;
            *mask |= 1u16 << bit;
        }
        *counter = counter.saturating_add(n);
    }

    pub(super) fn batch(
        &mut self,
        operation: VmOperation,
        pages: usize,
        outcome: Result<(), (usize, usize)>,
    ) {
        let a = &mut self.0;
        let (counter, bit) = match operation {
            VmOperation::Commit => (&mut a.commits, 0),
            VmOperation::Decommit => (&mut a.decommits, 1),
            _ => (&mut a.repairs, 2),
        };
        Self::add(counter, 1, &mut a.saturated, &mut self.1, bit);
        let width = match pages {
            1 => 0,
            2..=16 => 1,
            17..=256 => 2,
            _ => 3,
        };
        Self::add(
            &mut a.widths[width],
            1,
            &mut a.saturated,
            &mut self.1,
            6 + width,
        );
        let confirmed = match outcome {
            Ok(()) => pages,
            Err((prefix, unknown)) => {
                Self::add(&mut a.failures, 1, &mut a.saturated, &mut self.1, 3);
                if operation != VmOperation::Repair {
                    Self::add(&mut a.isolated, unknown, &mut a.saturated, &mut self.1, 4);
                }
                prefix
            }
        };
        if operation == VmOperation::Repair {
            Self::add(&mut a.repaired, confirmed, &mut a.saturated, &mut self.1, 5)
        }
    }

    pub(super) fn observe(&mut self, free: usize, uncertain: usize) {
        self.0.peak_free = self.0.peak_free.max(free);
        self.0.peak_quarantined = self.0.peak_quarantined.max(uncertain);
    }
}

#[cfg(all(test, feature = "diagnostics", feature = "inspect-ext"))]
#[test]
fn detail_activity_distinguishes_reaching_max_from_overflow() {
    let mut a = Activity::default();
    a.0.commits = usize::MAX - 1;
    a.0.decommits = usize::MAX;
    a.batch(VmOperation::Commit, 1, Ok(()));
    a.batch(VmOperation::Decommit, 2, Ok(()));
    assert_eq!(a.0.commits, usize::MAX);
    assert_eq!(a.0.decommits, usize::MAX);
    assert!(a.0.saturated);
    assert!(!a.exceeded(0));
    assert!(a.exceeded(1));
    assert!(!a.exceeded(6));
}
