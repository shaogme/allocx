//! Explicit NUMA policy for VM-backed extent sources.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{
    error::Error,
    fmt::{self, Display, Formatter},
    ops::Range,
    ptr::NonNull,
};

use allocx_core::{
    AllocRequest, BudgetError, BudgetPort, Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
    Unmetered, Vm,
};
use allocx_source::{
    BoundedExtentSource, Extent, ExtentSource, PurgeStep, ReclaimFree, SourceError,
};
use allocx_vm::{
    ActivationError, BatchFailure, CommitBounds, MaintenanceError, MaintenanceReport, MappingState,
    PageStates, PurgeLimits, ReclaimError, ReclaimReport, VmError, VmFinish, VmOperation,
    VmPlacement, VmPlacementError, VmPlacementQueryError, VmSource,
};

/// Maximum node id representable by the fixed-size placement mask.
const MAX_NODE_MASK_BITS: usize = 4096;

/// A validated node mask borrowed from caller-owned storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NodeSet<'nodes> {
    words: &'nodes [usize],
}

/// Why a caller-provided node mask is invalid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodeSetError {
    /// A placement node mask must select at least one node.
    Empty,
    /// The mask exceeds the maximum representable node id.
    TooManyNodes,
    /// The final word is zero, so the mask has a non-canonical trailing range.
    TrailingZeroWord,
}

impl Display for NodeSetError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("NUMA node set is empty"),
            Self::TooManyNodes => formatter.write_str("NUMA node set exceeds its fixed limit"),
            Self::TrailingZeroWord => formatter.write_str("NUMA node set has a trailing zero word"),
        }
    }
}

impl Error for NodeSetError {}

impl<'nodes> NodeSet<'nodes> {
    /// Maximum node id representable by a fixed-size placement mask.
    pub const fn max_node_mask_bits() -> usize {
        MAX_NODE_MASK_BITS
    }

    /// Validates a native-word bit mask without allocating or copying it.
    pub fn try_new(words: &'nodes [usize]) -> Result<Self, NodeSetError> {
        if words.is_empty() {
            return Err(NodeSetError::Empty);
        }
        let maximum_words = MAX_NODE_MASK_BITS / usize::BITS as usize;
        if words.len() > maximum_words {
            return Err(NodeSetError::TooManyNodes);
        }
        if words.last() == Some(&0) {
            return Err(NodeSetError::TrailingZeroWord);
        }
        Ok(Self { words })
    }

    /// Returns the borrowed native-word mask.
    pub const fn words(self) -> &'nodes [usize] {
        self.words
    }

    /// Reports whether the mask selects `node`.
    pub fn contains(self, node: usize) -> bool {
        let word_index = node / usize::BITS as usize;
        self.words
            .get(word_index)
            .is_some_and(|word| word & (1usize << (node % usize::BITS as usize)) != 0)
    }
}

/// Platform-independent policy requested for newly activated VM pages.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NumaPolicy<'nodes> {
    /// Inherit the current thread policy, or the system default when none is configured.
    Default,
    /// Use the node local to the CPU that faults each page.
    LocalAtFault,
    /// Prefer one node while allowing operating-system fallback.
    Preferred(usize),
    /// Restrict placement to the selected nodes.
    Bind(NodeSet<'nodes>),
    /// Interleave pages across the selected nodes.
    Interleave(NodeSet<'nodes>),
}

/// Stable policy category included in placement reports.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PolicyKind {
    /// Operating-system default policy.
    Default,
    /// Local placement at first fault.
    LocalAtFault,
    /// Preferred-node placement.
    Preferred,
    /// Placement restricted to a node set.
    Bind,
    /// Interleaved placement across a node set.
    Interleave,
}

impl<'nodes> NumaPolicy<'nodes> {
    /// Returns the request category without exposing the selected node ids.
    pub const fn kind(self) -> PolicyKind {
        match self {
            Self::Default => PolicyKind::Default,
            Self::LocalAtFault => PolicyKind::LocalAtFault,
            Self::Preferred(_) => PolicyKind::Preferred,
            Self::Bind(_) => PolicyKind::Bind,
            Self::Interleave(_) => PolicyKind::Interleave,
        }
    }

    fn vm_placement(self) -> VmPlacement<'nodes> {
        match self {
            Self::Default => VmPlacement::Default,
            Self::LocalAtFault => VmPlacement::LocalAtFault,
            Self::Preferred(node) => VmPlacement::Preferred(node),
            Self::Bind(nodes) => VmPlacement::Bind(nodes.words()),
            Self::Interleave(nodes) => VmPlacement::Interleave(nodes.words()),
        }
    }
}

/// How a source handles an unsupported or rejected placement request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Enforcement {
    /// Reject construction unless the requested VM policy is installed.
    Strict,
    /// Fall back to the OS default and report why the request degraded.
    BestEffort,
}

/// A policy and its explicit enforcement mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlacementPolicy<'nodes> {
    policy: NumaPolicy<'nodes>,
    enforcement: Enforcement,
}

impl<'nodes> PlacementPolicy<'nodes> {
    /// Creates a policy request with an explicit strictness mode.
    pub const fn new(policy: NumaPolicy<'nodes>, enforcement: Enforcement) -> Self {
        Self {
            policy,
            enforcement,
        }
    }

    /// Returns the requested policy category.
    pub const fn kind(self) -> PolicyKind {
        self.policy.kind()
    }
}

/// Why a best-effort placement request fell back to default policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DegradationReason {
    /// The selected VM backend does not implement this policy.
    UnsupportedBackend,
    /// The VM backend rejected the policy request.
    BackendRejected,
}

/// Whether the configured request was accepted or degraded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlacementResult {
    /// The VM backend accepted installation of the requested policy.
    Accepted,
    /// The request fell back to the OS default policy.
    Degraded(DegradationReason),
}

/// The policy configuration result for a source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlacementReport {
    /// Requested policy category, without copying caller-owned node masks.
    pub requested: PolicyKind,
    /// Whether the backend accepted the request or defaulted it.
    pub result: PlacementResult,
}

/// A successful extent acquisition paired with its configured-policy report.
pub struct PlacementOutcome {
    /// The unique lease acquired from the NUMA source.
    pub extent: Extent,
    /// The source's accepted or degraded policy result.
    pub report: PlacementReport,
}

/// One explicitly queried physical page node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlacementObservation {
    /// NUMA node reported by the operating system at query time.
    pub node_id: usize,
}

/// Why strict source construction failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum NumaInitFailure {
    /// This backend does not implement the requested policy semantics.
    UnsupportedPolicy,
    /// The preferred node cannot be represented by the fixed node mask.
    InvalidNode,
    /// The source was used or configured before NUMA setup.
    SourceAlreadyUsed,
    /// The backend rejected the requested policy.
    BackendRejected,
    /// The backend rejected both the requested policy and a reset to default.
    DefaultResetFailed,
    /// Reservation or unmap failed during reset.
    DefaultResetBackend(VmOperation),
    /// A replacement was denied by the reservation budget.
    Budget(BudgetError),
}

/// A configuration error that retains the VM source for recovery or close.
pub struct NumaInitError<'metadata, P: BudgetPort<Vm> = Unmetered> {
    source: VmSource<'metadata, P>,
    failure: NumaInitFailure,
}

impl NumaInitFailure {
    const fn from_vm(error: VmPlacementError) -> Self {
        match error {
            VmPlacementError::Unsupported => Self::UnsupportedPolicy,
            VmPlacementError::InvalidNodeMask => Self::InvalidNode,
            VmPlacementError::SourceAlreadyUsed => Self::SourceAlreadyUsed,
            VmPlacementError::Budget(reason) => Self::Budget(reason),
            VmPlacementError::Reset(operation) => Self::DefaultResetBackend(operation),
            VmPlacementError::Backend => Self::BackendRejected,
            _ => Self::BackendRejected,
        }
    }
}

impl<'metadata, P: BudgetPort<Vm>> NumaInitError<'metadata, P> {
    /// Returns the fixed failure category.
    pub const fn failure(&self) -> NumaInitFailure {
        self.failure
    }

    /// Returns the source after failed setup so its reservation remains owned.
    pub fn into_source(self) -> VmSource<'metadata, P> {
        self.source
    }
}

impl<P: BudgetPort<Vm>> Display for NumaInitError<'_, P> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "NUMA source setup failed: {:?}", self.failure)
    }
}

impl<P: BudgetPort<Vm>> fmt::Debug for NumaInitError<'_, P> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NumaInitError")
            .field("failure", &self.failure)
            .finish_non_exhaustive()
    }
}

impl<P: BudgetPort<Vm>> Error for NumaInitError<'_, P> {}

/// A VM-backed extent source with one explicit NUMA placement policy.
pub struct NumaVmSource<'metadata, P: BudgetPort<Vm> = Unmetered> {
    source: VmSource<'metadata, P>,
    report: PlacementReport,
    degraded_acquisitions: usize,
    counter_saturated: bool,
}

/// Setup returns an owned source on both paths, without a boxed error or hidden allocation.
#[must_use]
pub enum NumaSetup<'m, P: BudgetPort<Vm> = Unmetered> {
    /// Policy installed (or reported explicit degradation).
    Configured(NumaVmSource<'m, P>),
    /// Configuration failed. Inspect the retained owner before retrying or closing.
    Rejected(NumaInitError<'m, P>),
}

impl<'metadata, P: BudgetPort<Vm>> NumaVmSource<'metadata, P> {
    /// Configures placement while the VM pages are inactive, before the next page activation.
    pub fn try_new(
        mut source: VmSource<'metadata, P>,
        placement: PlacementPolicy<'_>,
    ) -> NumaSetup<'metadata, P> {
        let requested = placement.kind();
        let vm_placement = placement.policy.vm_placement();
        if let NumaPolicy::Preferred(node) = placement.policy
            && node >= MAX_NODE_MASK_BITS
        {
            return NumaSetup::Rejected(Self::init_error(source, NumaInitFailure::InvalidNode));
        }
        let support = VmSource::supports_placement(vm_placement.kind());
        if !support {
            if placement.enforcement == Enforcement::Strict {
                return NumaSetup::Rejected(Self::init_error(
                    source,
                    NumaInitFailure::UnsupportedPolicy,
                ));
            }
            return Self::defaulted_source(
                source,
                requested,
                DegradationReason::UnsupportedBackend,
            );
        }
        match source.try_configure_placement(vm_placement) {
            Ok(()) => NumaSetup::Configured(Self::configured(
                source,
                requested,
                PlacementResult::Accepted,
            )),
            Err(VmPlacementError::Unsupported)
                if placement.enforcement == Enforcement::BestEffort =>
            {
                Self::defaulted_source(source, requested, DegradationReason::UnsupportedBackend)
            }
            Err(VmPlacementError::Backend) => {
                Self::rejected_source(source, requested, placement.enforcement)
            }
            Err(error) => {
                NumaSetup::Rejected(Self::init_error(source, NumaInitFailure::from_vm(error)))
            }
        }
    }

    /// Returns the configured policy result for later diagnostics.
    pub const fn placement_report(&self) -> PlacementReport {
        self.report
    }

    /// Returns the page granularity of the wrapped VM reservation.
    pub const fn page_size(&self) -> usize {
        self.source.page_size()
    }

    /// Returns the page-rounded size of the wrapped VM reservation.
    pub fn reserved_bytes(&self) -> usize {
        self.source.reserved_bytes()
    }

    /// Returns the source-committed bytes, including live extent leases.
    pub fn confirmed_reserved_bytes(&self) -> Option<usize> {
        self.source.confirmed_reserved_bytes()
    }

    /// Exact activated bytes when all effects are confirmed.
    pub fn committed_bytes(&self) -> Option<usize> {
        self.source.committed_bytes()
    }

    /// The current confirmed and possible activation.
    pub fn commit_bounds(&self) -> CommitBounds {
        self.source.commit_bounds()
    }

    /// Reports a sealed, vacant or otherwise unavailable reservation.
    pub fn mapping_state(&self) -> MappingState {
        self.source.mapping_state()
    }

    /// Last failed page batch, independent of placement diagnostics.
    pub fn last_failure(&self) -> Option<BatchFailure> {
        self.source.last_failure()
    }

    /// Reports watermark demand without performing any work.
    pub fn purge_due(&self) -> bool {
        self.source.purge_due()
    }

    /// Forwards bounded C-only maintenance without changing placement.
    pub fn try_purge_step(
        &mut self,
        limits: PurgeLimits,
    ) -> Result<MaintenanceReport, MaintenanceError> {
        self.source.try_purge_step(limits)
    }

    /// Explicitly restores uncertain pages, without touching any leases.
    pub fn try_repair(
        &mut self,
        range: Range<usize>,
        limits: PurgeLimits,
    ) -> Result<MaintenanceReport, MaintenanceError> {
        self.source.try_repair(range, limits)
    }

    /// Returns a read-only logical page view.
    pub fn page_states(&self) -> PageStates<'_> {
        self.source.page_states()
    }

    /// Decommits free pages through the wrapped VM source and preserves partial progress.
    pub fn try_decommit_free(
        &mut self,
        target_bytes: usize,
    ) -> Result<ReclaimReport, ReclaimError> {
        self.source.try_decommit_free(target_bytes)
    }

    /// Acquires an extent and includes the source's placement result.
    pub fn try_acquire_with_report(
        &mut self,
        request: AllocRequest,
    ) -> Result<PlacementOutcome, SourceError> {
        self.try_acquire_detailed(request)
            .map_err(ActivationError::error)
    }

    /// Acquires an extent with placement and preserves the VM's precise failure details.
    pub fn try_acquire_detailed(
        &mut self,
        request: AllocRequest,
    ) -> Result<PlacementOutcome, ActivationError> {
        let extent = self.source.try_acquire_detailed(request)?;
        if matches!(self.report.result, PlacementResult::Degraded(_)) {
            self.record_degraded_acquisition();
        }
        Ok(PlacementOutcome {
            extent,
            report: self.report,
        })
    }

    /// Queries the current node for the page containing `address` when the OS allows it.
    pub fn observe_placement(
        &self,
        address: NonNull<u8>,
    ) -> Result<PlacementObservation, VmPlacementQueryError> {
        self.source
            .query_placement(address)
            .map(|node_id| PlacementObservation { node_id })
    }

    /// Closes in place. An uncertain release permanently seals the wrapped source.
    pub fn try_close(&mut self) -> Result<(), VmError> {
        self.source.try_close()
    }

    /// Consumes the wrapper and returns the original storage or a retained owner.
    pub fn try_into_metadata(self) -> VmFinish<'metadata, Self> {
        let Self {
            source,
            report,
            degraded_acquisitions,
            counter_saturated,
        } = self;
        match source.try_into_metadata() {
            VmFinish::Closed(metadata) => VmFinish::Closed(metadata),
            VmFinish::Lost {
                metadata,
                reserved_upper,
                committed_upper,
            } => VmFinish::Lost {
                metadata,
                reserved_upper,
                committed_upper,
            },
            VmFinish::Retry { source, error } => VmFinish::Retry {
                source: Self {
                    source,
                    report,
                    degraded_acquisitions,
                    counter_saturated,
                },
                error,
            },
        }
    }

    fn configured(
        source: VmSource<'metadata, P>,
        requested: PolicyKind,
        result: PlacementResult,
    ) -> Self {
        Self {
            source,
            report: PlacementReport { requested, result },
            degraded_acquisitions: 0,
            counter_saturated: false,
        }
    }

    fn defaulted_source(
        mut source: VmSource<'metadata, P>,
        requested: PolicyKind,
        reason: DegradationReason,
    ) -> NumaSetup<'metadata, P> {
        match source.try_configure_placement(VmPlacement::Default) {
            Ok(()) => NumaSetup::Configured(Self::configured(
                source,
                requested,
                PlacementResult::Degraded(reason),
            )),
            Err(error) => {
                NumaSetup::Rejected(Self::init_error(source, NumaInitFailure::from_vm(error)))
            }
        }
    }

    fn rejected_source(
        mut source: VmSource<'metadata, P>,
        requested: PolicyKind,
        enforcement: Enforcement,
    ) -> NumaSetup<'metadata, P> {
        if enforcement == Enforcement::Strict {
            return NumaSetup::Rejected(Self::init_error(source, NumaInitFailure::BackendRejected));
        }
        match source.try_reset_placement() {
            Ok(()) => NumaSetup::Configured(Self::configured(
                source,
                requested,
                PlacementResult::Degraded(DegradationReason::BackendRejected),
            )),
            Err(reason @ (VmPlacementError::Budget(_) | VmPlacementError::Reset(_))) => {
                NumaSetup::Rejected(Self::init_error(source, NumaInitFailure::from_vm(reason)))
            }
            Err(_) => NumaSetup::Rejected(Self::init_error(
                source,
                NumaInitFailure::DefaultResetFailed,
            )),
        }
    }

    fn init_error(
        source: VmSource<'metadata, P>,
        failure: NumaInitFailure,
    ) -> NumaInitError<'metadata, P> {
        NumaInitError { source, failure }
    }

    fn record_degraded_acquisition(&mut self) {
        match self.degraded_acquisitions.checked_add(1) {
            Some(count) => self.degraded_acquisitions = count,
            None => {
                self.degraded_acquisitions = usize::MAX;
                self.counter_saturated = true;
            }
        }
    }
}

// SAFETY: The wrapper forwards the exact extent length bound unchanged.
unsafe impl<P: BudgetPort<Vm>> BoundedExtentSource for NumaVmSource<'_, P> {
    fn max_extent_len(&self, request: AllocRequest) -> Result<usize, SourceError> {
        self.source.max_extent_len(request)
    }
}

// SAFETY: The wrapped VM source owns each lease and placement is fixed before acquisition.
unsafe impl<P: BudgetPort<Vm>> ExtentSource for NumaVmSource<'_, P> {
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError> {
        self.try_acquire_with_report(request)
            .map(|outcome| outcome.extent)
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        // SAFETY: The caller must return the unique extent previously acquired from this wrapper.
        unsafe { self.source.release_extent(extent) };
    }
}

// SAFETY: The backend only reclaims CommittedFree pages, never active leases.
unsafe impl<P: BudgetPort<Vm>> ReclaimFree for NumaVmSource<'_, P> {
    type Report = ReclaimReport;
    type Error = ReclaimError;

    fn try_reclaim_free(&mut self, target: usize) -> Result<Self::Report, Self::Error> {
        self.try_decommit_free(target)
    }
}

// SAFETY: Bounded maintenance delegates to the same exclusive VM owner.
unsafe impl<P: BudgetPort<Vm>> PurgeStep for NumaVmSource<'_, P> {
    type Limits = PurgeLimits;
    type Report = MaintenanceReport;
    type Error = MaintenanceError;

    fn try_purge_step(&mut self, limits: Self::Limits) -> Result<Self::Report, Self::Error> {
        Self::try_purge_step(self, limits)
    }
}

impl<P: BudgetPort<Vm>> Inspect for NumaVmSource<'_, P> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let node = output.push_node(
            "allocx-numa::NumaVmSource",
            None,
            parent,
            MemoryStats::default(),
        );
        let Some(node) = node else {
            return;
        };
        let _ = output.push_counter(
            node,
            "allocx-numa::placement_degraded",
            self.degraded_acquisitions,
            self.counter_saturated,
        );
        #[cfg(feature = "inspect-ext")]
        if output.diagnostic_report().is_some() {
            use allocx_core::diagnostics::{
                Reading::{Exact, Saturated, Unavailable},
                Reason,
                Window::Node,
            };
            use diag::{DEGRADED, POLICY, REASON, RESULT};
            let policy = match self.report.requested {
                PolicyKind::Default => 0,
                PolicyKind::LocalAtFault => 1,
                PolicyKind::Preferred => 2,
                PolicyKind::Bind => 3,
                PolicyKind::Interleave => 4,
            };
            let reason = match self.report.result {
                PlacementResult::Accepted => Unavailable(Reason::NotApplicable),
                PlacementResult::Degraded(DegradationReason::UnsupportedBackend) => Exact(1),
                PlacementResult::Degraded(DegradationReason::BackendRejected) => Exact(2),
            };
            output.record(node, &POLICY, Exact(policy), Node);
            output.record(
                node,
                &RESULT,
                Exact(usize::from(matches!(
                    self.report.result,
                    PlacementResult::Degraded(_)
                ))),
                Node,
            );
            output.record(node, &REASON, reason, Node);
            output.record(
                node,
                &DEGRADED,
                if self.counter_saturated {
                    Saturated
                } else {
                    Exact(self.degraded_acquisitions)
                },
                Node,
            );
        }
        self.source.inspect(output, Some(node));
    }
}

#[cfg(test)]
mod tests {
    use allocx_core::{AllocRequest, BudgetAxis, BudgetError, Inspect, InspectOutput, Vm};
    use allocx_quota::{Book, BudgetLimits};
    use allocx_source::{BoundedExtentSource, ExtentSource, SourceError};
    use core::alloc::Layout;

    use super::{
        Enforcement, NodeSet, NodeSetError, NumaPolicy, NumaSetup, NumaVmSource, PlacementPolicy,
        PlacementResult, PolicyKind,
    };

    use allocx_vm::{PageState, VmError, VmPlacementKind, VmSource};

    #[cfg(target_os = "linux")]
    use super::{DegradationReason, NumaInitFailure};
    #[cfg(target_os = "linux")]
    use allocx_vm::{VmPlacement, VmPlacementError, VmPlacementQueryError};

    #[test]
    fn node_sets_validate_masks_and_select_bits() {
        let empty = NodeSet::try_new(&[]);
        assert_eq!(empty, Err(NodeSetError::Empty));
        assert_eq!(
            NodeSet::try_new(&[1, 0]),
            Err(NodeSetError::TrailingZeroWord)
        );
        let mask = [0b101usize];
        let nodes = NodeSet::try_new(&mask)
            .unwrap_or_else(|error| panic!("valid node mask was rejected: {error}"));
        assert!(nodes.contains(0));
        assert!(!nodes.contains(1));
        assert!(nodes.contains(2));
    }

    #[test]
    fn each_policy_has_a_declared_backend_result() {
        assert!(VmSource::supports_placement(VmPlacementKind::Default));
        #[cfg(target_os = "linux")]
        for kind in [
            VmPlacementKind::LocalAtFault,
            VmPlacementKind::Preferred,
            VmPlacementKind::Bind,
            VmPlacementKind::Interleave,
        ] {
            assert!(VmSource::supports_placement(kind));
        }
        #[cfg(any(target_os = "android", target_os = "windows"))]
        for kind in [
            VmPlacementKind::LocalAtFault,
            VmPlacementKind::Preferred,
            VmPlacementKind::Bind,
            VmPlacementKind::Interleave,
        ] {
            assert!(!VmSource::supports_placement(kind));
        }

        let mask = [1usize];
        let nodes = NodeSet::try_new(&mask)
            .unwrap_or_else(|error| panic!("valid node mask was rejected: {error}"));
        let policies = [
            NumaPolicy::Default,
            NumaPolicy::LocalAtFault,
            NumaPolicy::Preferred(0),
            NumaPolicy::Bind(nodes),
            NumaPolicy::Interleave(nodes),
        ];
        let expected = [
            PolicyKind::Default,
            PolicyKind::LocalAtFault,
            PolicyKind::Preferred,
            PolicyKind::Bind,
            PolicyKind::Interleave,
        ];
        for (policy, expected_kind) in policies.into_iter().zip(expected) {
            assert_eq!(policy.kind(), expected_kind);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn node_set_and_native_vm_agree_on_the_exact_encoding_limit() {
        let limit = NodeSet::max_node_mask_bits();
        for (node, encodable) in [(limit - 1, true), (limit, false)] {
            let mut metadata = [PageState::ReservedFree; 1];
            let mut source = VmSource::try_new(1, &mut metadata).expect("reserve one page");
            let result = source.try_configure_placement(VmPlacement::Preferred(node));
            if encodable {
                // A legal physical node number need not exist or be available on this host.
                assert!(matches!(result, Ok(()) | Err(VmPlacementError::Backend)));
            } else {
                assert_eq!(result, Err(VmPlacementError::InvalidNodeMask));
            }
            source.try_close().expect("close original reservation");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_policy_calls_are_accepted_or_reported_as_degraded() {
        let mask = [1usize];
        let nodes = NodeSet::try_new(&mask)
            .unwrap_or_else(|error| panic!("valid node mask was rejected: {error}"));
        let policies = [
            NumaPolicy::LocalAtFault,
            NumaPolicy::Preferred(0),
            NumaPolicy::Bind(nodes),
            NumaPolicy::Interleave(nodes),
        ];
        let request = AllocRequest::try_new(
            Layout::from_size_align(1, 1).unwrap_or_else(|_| panic!("test layout is valid")),
        )
        .unwrap_or_else(|_| panic!("test request is valid"));
        for policy in policies {
            let expected = policy.kind();
            let mut metadata = [PageState::ReservedFree; 16];
            let vm_source = VmSource::try_new(64 * 1024, &mut metadata)
                .unwrap_or_else(|error| panic!("VM source creation failed: {}", error.error()));
            let mut source = match NumaVmSource::try_new(
                vm_source,
                PlacementPolicy::new(policy, Enforcement::BestEffort),
            ) {
                NumaSetup::Configured(source) => source,
                NumaSetup::Rejected(error) => panic!("best-effort setup did not recover: {error}"),
            };
            let outcome = source
                .try_acquire_with_report(request)
                .unwrap_or_else(|error| panic!("policy source acquisition failed: {error}"));
            assert_eq!(outcome.report.requested, expected);
            assert_eq!(outcome.report, source.placement_report());
            let address = outcome.extent.base();
            // SAFETY: the fresh one-byte lease is writable and has no other users.
            unsafe { address.as_ptr().write_volatile(1) };
            // The kernel may deny this diagnostic. Neither node zero nor any
            // requested node follows from a successful policy installation.
            assert!(matches!(
                source.observe_placement(address),
                Ok(_) | Err(VmPlacementQueryError::Unavailable)
            ));
            // SAFETY: The extent is the unique lease returned by this source and has no derived blocks.
            unsafe { source.release_extent(outcome.extent) };
            assert!(source.try_close().is_ok());
        }
    }

    #[test]
    fn default_source_reports_acquisition_and_inspect_state() {
        let mut metadata = [PageState::ReservedFree; 16];
        let source = VmSource::try_new(64 * 1024, &mut metadata)
            .unwrap_or_else(|error| panic!("VM source creation failed: {}", error.error()));
        let policy = PlacementPolicy::new(NumaPolicy::Default, Enforcement::Strict);
        let mut source = match NumaVmSource::try_new(source, policy) {
            NumaSetup::Configured(source) => source,
            NumaSetup::Rejected(error) => panic!("default NUMA source creation failed: {error}"),
        };
        let page_size = source.page_size();
        let request = AllocRequest::try_new(
            Layout::from_size_align(1, 1).unwrap_or_else(|_| panic!("test layout is valid")),
        )
        .unwrap_or_else(|_| panic!("test request is valid"));
        let outcome = source
            .try_acquire_with_report(request)
            .unwrap_or_else(|error| panic!("default source acquisition failed: {error}"));
        assert_eq!(outcome.report.requested, PolicyKind::Default);
        assert_eq!(outcome.report.result, PlacementResult::Accepted);

        let mut nodes = [None; 2];
        let mut counters = [None; 5];
        let mut output = InspectOutput::new(&mut nodes, &mut counters)
            .unwrap_or_else(|_| panic!("empty inspect buffers were rejected"));
        source.inspect(&mut output, None);
        assert_eq!(output.report().nodes_written(), 2);
        assert_eq!(output.report().counters_written(), 5);
        let error = match source.try_close() {
            Ok(()) => panic!("a live extent must prevent closing the NUMA source"),
            Err(error) => error,
        };
        assert_eq!(error, VmError::ActiveLeases(1));
        // SAFETY: The extent is the unique lease returned by this source and has no derived blocks.
        unsafe { source.release_extent(outcome.extent) };
        let reclaimed = source
            .try_decommit_free(page_size)
            .unwrap_or_else(|error| panic!("NUMA source page reclaim failed: {error}"));
        assert_eq!(reclaimed.bytes_decommitted(), page_size);
        assert_eq!(source.committed_bytes(), Some(0));
        assert!(
            source
                .page_states()
                .iter()
                .all(|state| state == PageState::ReservedFree)
        );
        assert!(source.try_close().is_ok());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn best_effort_reports_a_rejected_node_and_uses_default_policy() {
        let mut metadata = [PageState::ReservedFree; 16];
        let source = VmSource::try_new(64 * 1024, &mut metadata)
            .unwrap_or_else(|error| panic!("VM source creation failed: {}", error.error()));
        let policy = PlacementPolicy::new(
            NumaPolicy::Preferred(NodeSet::max_node_mask_bits() - 1),
            Enforcement::BestEffort,
        );
        let source = match NumaVmSource::try_new(source, policy) {
            NumaSetup::Configured(source) => source,
            NumaSetup::Rejected(error) => panic!("best-effort source creation failed: {error}"),
        };
        assert_eq!(source.placement_report().requested, PolicyKind::Preferred);
        assert_eq!(
            source.placement_report().result,
            PlacementResult::Degraded(DegradationReason::BackendRejected)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn strict_rejection_returns_the_source_without_publishing_a_numa_wrapper() {
        let mut metadata = [PageState::ReservedFree; 16];
        let source = VmSource::try_new(64 * 1024, &mut metadata)
            .unwrap_or_else(|error| panic!("VM source creation failed: {}", error.error()));
        let policy = PlacementPolicy::new(
            NumaPolicy::Preferred(NodeSet::max_node_mask_bits() - 1),
            Enforcement::Strict,
        );
        let error = match NumaVmSource::try_new(source, policy) {
            NumaSetup::Configured(_) => {
                panic!("an unavailable preferred node was unexpectedly accepted")
            }
            NumaSetup::Rejected(error) => error,
        };
        assert_eq!(error.failure(), NumaInitFailure::BackendRejected);
        assert!(error.into_source().try_close().is_ok());
    }

    #[test]
    fn default_numa_wrapper_reuses_exact_vm_admission_and_forwards_lease_bound() {
        let mut metadata = [PageState::ReservedFree; 4];
        let mut probe = VmSource::try_new(1, &mut metadata).expect("page size");
        let page = probe.page_size();
        probe.try_close().expect("probe closed");
        drop(probe);
        let book = Book::<1>::new(
            BudgetLimits::unlimited()
                .with_metadata(4)
                .with_reservation(2 * page)
                .with_committed(page),
        );
        let vm =
            VmSource::try_new_budgeted(page + 1, &mut metadata, book.bind::<Vm>().expect("port"))
                .expect("budgeted reservation");
        let policy = PlacementPolicy::new(NumaPolicy::Default, Enforcement::Strict);
        let NumaSetup::Configured(mut source) = NumaVmSource::try_new(vm, policy) else {
            panic!("default policy")
        };
        let request = AllocRequest::try_new(Layout::new::<u8>()).expect("request");
        assert_eq!(source.max_extent_len(request), Ok(page));
        let outcome = source
            .try_acquire_detailed(request)
            .expect("one activation");
        assert_eq!(book.snapshot().reservation().held, 2 * page);
        assert_eq!(book.snapshot().metadata().held, 4);
        assert_eq!(book.snapshot().committed().held, page);
        let denied = source.try_acquire_detailed(request).err().expect("C cap");
        assert_eq!(denied.error(), SourceError::QuotaExceeded);
        assert!(matches!(
            denied.budget(),
            Some(BudgetError::Limit {
                axis: BudgetAxis::Committed,
                ..
            })
        ));
        assert_eq!(source.try_close(), Err(VmError::ActiveLeases(1)));
        // SAFETY: No derived blocks remain; the error returned the same owner.
        unsafe { source.release_extent(outcome.extent) };
        assert_eq!(book.snapshot().committed().held, page);
        source.try_decommit_free(1).expect("discard");
        assert_eq!(source.committed_bytes(), Some(0));
        assert_eq!(book.snapshot().committed().held, 0);
        source.try_close().expect("close");
        drop(source);
        book.stop_admission();
        assert!(book.is_drained());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn strict_rejection_preserves_original_v_but_best_effort_must_reacquire() {
        for enforcement in [Enforcement::Strict, Enforcement::BestEffort] {
            let book = Book::<1>::new(BudgetLimits::unlimited());
            let mut metadata = [PageState::ReservedFree; 2];
            let vm = VmSource::try_new_budgeted(1, &mut metadata, book.bind::<Vm>().expect("port"))
                .expect("reserve");
            let page = vm.page_size();
            book.stop_admission();
            let policy = PlacementPolicy::new(
                NumaPolicy::Preferred(NodeSet::max_node_mask_bits() - 1),
                enforcement,
            );
            let NumaSetup::Rejected(error) = NumaVmSource::try_new(vm, policy) else {
                panic!("rejected node")
            };
            let expected = match enforcement {
                Enforcement::Strict => NumaInitFailure::BackendRejected,
                Enforcement::BestEffort => NumaInitFailure::Budget(BudgetError::Closed),
            };
            assert_eq!(error.failure(), expected);
            let remaining = if enforcement == Enforcement::Strict {
                page
            } else {
                0
            };
            let mut source = error.into_source();
            assert_eq!(source.confirmed_reserved_bytes(), Some(remaining));
            assert_eq!(book.snapshot().reservation().held, remaining);
            assert_eq!(book.snapshot().metadata().held, 2);
            let request = AllocRequest::try_new(Layout::new::<u8>()).expect("request");
            assert!(source.try_acquire(request).is_err());
            source.try_close().expect("cleanup");
            drop(source);
            assert!(book.is_drained());
        }
    }
}

#[cfg(feature = "inspect-ext")]
mod metric_defs {
    use allocx_core::diagnostic_metrics;

    diagnostic_metrics! {"allocx-numa";
        POLICY:"requested_policy",Category,Code,Scalar,Current;
        RESULT:"placement_result",Category,Code,Scalar,Current;
        REASON:"degradation_reason",Category,Code,Scalar,Current;
        DEGRADED:"degraded_acquisitions",Counter,Calls,Scalar,SinceInit;
        HITS:"node_hits",Bucket,Observations,NodeId,Batch;
        OTHER:"other_nodes",Counter,Observations,Scalar,Batch;
        UNSUPPORTED:"unsupported",Counter,Observations,Scalar,Batch;
        UNAVAILABLE:"unavailable",Counter,Observations,Scalar,Batch;
        ERRORS:"other_errors",Counter,Observations,Scalar,Batch;
        ATTEMPTED:"attempted",Counter,Observations,Scalar,Batch;
    }
}

#[cfg(feature = "inspect-ext")]
/// Requested policy and realized configuration, separate from explicit
/// placement observations. Policy codes 0–4 denote default, local-at-fault,
/// preferred, bind, and interleave. Configuration result 0 is accepted, 1 is
/// degraded; reason codes 1 and 2 mean unsupported and backend rejection.
/// Observation buckets include repeated observations, not unique pages.
pub mod diag {
    pub use super::metric_defs::{
        ATTEMPTED, DEGRADED, ERRORS, HITS, OTHER, POLICY, REASON, RESULT, UNAVAILABLE, UNSUPPORTED,
    };
}
/// Fixed observation batch, never stores addresses or makes OS calls.
/// Caller supplies strictly increasing node IDs (at most 32). Counted
/// observations need not correspond to distinct pages.
#[cfg(feature = "inspect-ext")]
pub struct PlacementSamples<const N: usize> {
    ids: [usize; N],
    counts: [usize; N],
    rest: [usize; 4],
    attempted: usize,
    limit: usize,
}

#[cfg(feature = "inspect-ext")]
impl<const N: usize> PlacementSamples<N> {
    /// Starts an empty batch of at most `limit` submitted results. Rejects
    /// more than 32 node IDs or IDs that are not strictly increasing.
    /// Successful observations at unlisted nodes contribute to the other bucket.
    pub fn new(ids: [usize; N], limit: usize) -> Option<Self> {
        if N > 32 || ids.windows(2).any(|p| p[0] >= p[1]) {
            return None;
        }
        Some(Self {
            ids,
            counts: [0; N],
            rest: [0; 4],
            attempted: 0,
            limit,
        })
    }

    /// Number of additional results this batch accepts, including errors.
    pub fn remaining(&self) -> usize {
        self.limit - self.attempted
    }

    /// Records one explicitly obtained result, including a failed query.
    /// Returns false without changing the batch if its limit is exhausted.
    pub fn record(&mut self, result: Result<PlacementObservation, VmPlacementQueryError>) -> bool {
        if self.remaining() == 0 {
            return false;
        }
        self.attempted += 1;
        match result {
            Ok(v) => {
                if let Ok(i) = self.ids.binary_search(&v.node_id) {
                    self.counts[i] += 1
                } else {
                    self.rest[0] += 1
                }
            }
            Err(VmPlacementQueryError::Unsupported) => self.rest[1] += 1,
            Err(VmPlacementQueryError::Unavailable) => self.rest[2] += 1,
            Err(_) => self.rest[3] += 1,
        }
        true
    }
}

#[cfg(feature = "inspect-ext")]
impl<const N: usize> Inspect for PlacementSamples<N> {
    fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        use allocx_core::diagnostics::{Cost, Coverage, Reading::Exact, Window::Batch};
        use diag::{ATTEMPTED, ERRORS, HITS, OTHER, UNAVAILABLE, UNSUPPORTED};
        let Some(node) = out.push_node(
            "allocx-numa::PlacementSamples",
            None,
            parent,
            Default::default(),
        ) else {
            return;
        };
        let cover = Coverage::Sample {
            taken: self.attempted,
            eligible: None,
            method: "caller observations; repeats counted",
        };
        out.record(node, &ATTEMPTED, Exact(self.attempted), Batch);
        for (def, value) in [&OTHER, &UNSUPPORTED, &UNAVAILABLE, &ERRORS]
            .into_iter()
            .zip(self.rest)
        {
            if let Some(b) = out.prepare(node, def, 1, Cost::Cheap) {
                b.write(&[(None, Exact(value))], Batch, cover);
            }
        }
        if N != 0
            && let Some(b) = out.prepare(node, &HITS, N, Cost::Cheap)
        {
            let mut rows = [(None, Exact(0)); 32];
            for (i, row) in rows.iter_mut().take(N).enumerate() {
                *row = (Some(self.ids[i]), Exact(self.counts[i]));
            }
            b.write(&rows[..N], Batch, cover);
        }
    }
}

#[cfg(all(test, feature = "inspect-ext"))]
#[test]
fn detail_explicit_observation_counts_errors_without_fabricating_node_zero() {
    use allocx_core::diagnostics::{DiagnosticRequest, MetricDef, Reading::Exact, Window};
    use diag::{ATTEMPTED, ERRORS, HITS, OTHER, UNAVAILABLE, UNSUPPORTED};

    struct Expected {
        def: &'static MetricDef,
        index: Option<usize>,
        count: usize,
    }

    assert!(PlacementSamples::new([2, 2], 4).is_none());
    let mut batch = PlacementSamples::new([0, 2], 5).expect("batch");
    for observation in [
        Ok(PlacementObservation { node_id: 2 }),
        Ok(PlacementObservation { node_id: 2 }),
        Ok(PlacementObservation { node_id: 42 }),
        Err(VmPlacementQueryError::Unsupported),
        Err(VmPlacementQueryError::Unavailable),
    ] {
        assert!(batch.record(observation));
    }
    assert_eq!(batch.remaining(), 0);
    assert!(!batch.record(Ok(PlacementObservation { node_id: 0 })));
    let mut nodes = [None];
    let mut detail = [None; 7];
    let mut out = InspectOutput::with_diagnostics(
        &mut nodes,
        &mut [],
        &mut detail,
        DiagnosticRequest::cheap(),
    )
    .expect("out");
    out.capture(&batch);
    let values = out.diagnostics();
    assert_eq!(values.len(), 7);
    for Expected { def, index, count } in [
        Expected {
            def: &ATTEMPTED,
            index: None,
            count: 5,
        },
        Expected {
            def: &HITS,
            index: Some(2),
            count: 2,
        },
        Expected {
            def: &HITS,
            index: Some(0),
            count: 0,
        },
        Expected {
            def: &OTHER,
            index: None,
            count: 1,
        },
        Expected {
            def: &UNSUPPORTED,
            index: None,
            count: 1,
        },
        Expected {
            def: &UNAVAILABLE,
            index: None,
            count: 1,
        },
        Expected {
            def: &ERRORS,
            index: None,
            count: 0,
        },
    ] {
        assert!(values.iter().flatten().any(|r| r.def == def
            && r.index == index
            && r.value == Exact(count)
            && r.window == Window::Batch));
    }
}
