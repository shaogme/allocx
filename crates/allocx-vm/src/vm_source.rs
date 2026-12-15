use core::{mem::MaybeUninit, ops::Range, ptr::NonNull};

use crate::{
    backend::{BatchResult, NativeBackend, VmBackend},
    pages::{PageLayoutError, PageState, PageStates, Pages, VmMetadata, VmMode},
    protocol::{
        ActivationError, BatchFailure, CommitBounds, MaintenanceError, MaintenanceReport,
        PurgeLimits, PurgePolicy, ReclaimError, ReclaimReport, StepStop, VM_BACKEND_DOMAIN,
        VmError, VmOperation, VmOptions, VmPlacement, VmPlacementError, VmPlacementKind,
        VmPlacementQueryError, VmPlan,
    },
    reservation::{MappingState, Reservation, VmInitError},
};
use allocx_core::{
    AllocRequest, BudgetCharge, BudgetHold, BudgetPort, Inspect, InspectNodeIndex, InspectOutput,
    MemoryStats, MemoryStatsParts, Unmetered, Vm,
};
use allocx_source::{
    BoundedExtentSource, Extent, ExtentSource, PurgeStep, ReclaimFree, SourceError,
};

#[cfg(feature = "diagnostics")]
use crate::{
    pages::PageIndexStats,
    protocol::{Activity, VmActivity},
};

/// Consuming close distinguishes retained ownership from an uncertain unmap.
/// Neither a successfully released mapping nor an uncertain address can be retried.
#[must_use]
pub enum VmFinish<'m, S> {
    /// Mapping closed. The complete original metadata input is returned.
    Closed(VmMetadata<'m>),
    /// Still an owned mapping; the caller can finish releasing leases or retry close.
    Retry {
        /// Source with all lease and index state intact.
        source: S,
        /// Why release did not complete.
        error: VmError,
    },
    /// Only diagnostics and the independent table survive an uncertain unmap.
    Lost {
        /// The entire caller-owned metadata input.
        metadata: VmMetadata<'m>,
        /// Conservative reservation debit; not a claim of continued ownership.
        reserved_upper: usize,
        /// Conservative activation debit at the time of attempted release.
        committed_upper: usize,
    },
}

#[derive(Default)]
struct Counts {
    free: usize,
    leased: usize,
    uncertain: usize,
}

/// A source whose page table, including every index, is borrowed from the caller.
/// Whole leases remain writable even during failed or partial maintenance.
pub struct VmSource<'m, P: BudgetPort<Vm> = Unmetered> {
    mapping: Reservation<'m, P>,
    pages: Pages<'m>,
    page_size: usize,
    options: VmOptions,
    indexed: bool,
    counts: Counts,
    due: bool,
    cursor: usize,
    last_failure: Option<BatchFailure>,
    #[cfg(feature = "diagnostics")]
    activity: Activity,
}

impl<'m> VmSource<'m> {
    /// Reserves a page-rounded mapping using byte-per-page metadata and manual maintenance.
    pub fn try_new(bytes: usize, metadata: &'m mut [PageState]) -> Result<Self, VmInitError<'m>> {
        Self::try_with_options(bytes, metadata, VmOptions::default())
    }

    /// Configures batching and explicit maintenance on a flat table.
    pub fn try_with_options(
        bytes: usize,
        metadata: &'m mut [PageState],
        options: VmOptions,
    ) -> Result<Self, VmInitError<'m>> {
        let plan = VmPlan::try_new(bytes, VmMode::Flat, options);
        Self::open(plan, VmMetadata::Flat(metadata), NativeBackend::instance())
    }

    /// Binds the exact aligned prefix described by the Bitmap or Runs plan.
    /// Validation and reservation precede all metadata writes.
    pub fn try_indexed_in(
        plan: VmPlan,
        metadata: &'m mut [MaybeUninit<u8>],
    ) -> Result<Self, VmInitError<'m>> {
        Self::open(
            Ok(plan),
            VmMetadata::Indexed(metadata),
            NativeBackend::instance(),
        )
    }

    pub(super) fn open(
        plan: Result<VmPlan, VmError>,
        metadata: VmMetadata<'m>,
        backend: &'m dyn VmBackend,
    ) -> Result<Self, VmInitError<'m>> {
        Self::open_budgeted(plan, metadata, backend, Unmetered)
    }

    /// OS capabilities, not a guarantee that a particular placement will be accepted.
    pub fn supports_placement(kind: VmPlacementKind) -> bool {
        NativeBackend::instance().supports_placement(kind)
    }
}

impl<'m, P: BudgetPort<Vm>> VmSource<'m, P> {
    /// Binds a flat table and charges its full slice and rounded address reservation.
    pub fn try_new_budgeted(
        bytes: usize,
        metadata: &'m mut [PageState],
        budget: P,
    ) -> Result<Self, VmInitError<'m, P>> {
        Self::try_with_options_budgeted(bytes, metadata, VmOptions::default(), budget)
    }

    /// Binds a budgeted flat table with explicit batch and purge settings.
    pub fn try_with_options_budgeted(
        bytes: usize,
        metadata: &'m mut [PageState],
        options: VmOptions,
        budget: P,
    ) -> Result<Self, VmInitError<'m, P>> {
        Self::open_budgeted(
            VmPlan::try_new(bytes, VmMode::Flat, options),
            VmMetadata::Flat(metadata),
            NativeBackend::instance(),
            budget,
        )
    }

    /// Binds a budgeted indexed source, including charges for its borrowed index storage.
    pub fn try_indexed_budgeted_in(
        plan: VmPlan,
        metadata: &'m mut [MaybeUninit<u8>],
        budget: P,
    ) -> Result<Self, VmInitError<'m, P>> {
        Self::open_budgeted(
            Ok(plan),
            VmMetadata::Indexed(metadata),
            NativeBackend::instance(),
            budget,
        )
    }

    #[cfg(test)]
    pub(super) fn try_new_with_backend(
        bytes: usize,
        metadata: &'m mut [PageState],
        backend: &'m dyn VmBackend,
        budget: P,
    ) -> Result<Self, VmInitError<'m, P>> {
        let options = VmOptions {
            max_batch_pages: 1,
            ..VmOptions::default()
        };
        Self::open_budgeted(
            VmPlan::plan(backend, bytes, VmMode::Flat, options, &[]),
            VmMetadata::Flat(metadata),
            backend,
            budget,
        )
    }

    pub(super) fn open_budgeted(
        plan: Result<VmPlan, VmError>,
        metadata: VmMetadata<'m>,
        backend: &'m dyn VmBackend,
        budget: P,
    ) -> Result<Self, VmInitError<'m, P>> {
        let plan = match plan {
            Ok(value) => value,
            Err(error) => {
                return Err(VmInitError::new(
                    metadata,
                    error,
                    Reservation::empty(backend, 0, budget),
                ));
            }
        };
        let page_size = plan.page_size();
        let mut mapping = Reservation::empty(backend, plan.reserved_len(), budget);
        if backend.page_size() != Some(page_size) {
            return Err(VmInitError::new(
                metadata,
                VmError::InvalidPageSize,
                mapping,
            ));
        }
        let layout = plan.page_layout();
        if let Err(error) = layout.validate(&metadata) {
            let error = match error {
                PageLayoutError::TooSmall { required, supplied }
                    if layout.mode() == VmMode::Flat =>
                {
                    VmError::MetadataTooSmall {
                        required_pages: required,
                        available_pages: supplied,
                    }
                }
                other => VmError::Layout(other),
            };
            return Err(VmInitError::new(metadata, error, mapping));
        }
        let table_bytes = match &metadata {
            VmMetadata::Flat(input) => core::mem::size_of_val(&**input),
            VmMetadata::Indexed(input) => core::mem::size_of_val(&**input),
        };
        let base = match mapping.reserve(page_size, table_bytes) {
            Ok(ptr) => ptr,
            Err(error) => return Err(VmInitError::new(metadata, error, mapping)),
        };
        let pages = Pages::new(metadata, layout, base.addr().get() / page_size);
        Ok(Self {
            mapping,
            pages,
            page_size,
            options: plan.options(),
            indexed: layout.mode() != VmMode::Flat,
            counts: Counts::default(),
            due: false,
            cursor: 0,
            last_failure: None,
            #[cfg(feature = "diagnostics")]
            activity: Activity::default(),
        })
    }

    /// Returns the operating system page size.
    pub const fn page_size(&self) -> usize {
        self.page_size
    }

    /// Installs a policy only when all pages are inactive.
    pub fn try_configure_placement(
        &mut self,
        placement: VmPlacement<'_>,
    ) -> Result<(), VmPlacementError> {
        if self.reserved_free_pages() != self.pages.len() {
            return Err(VmPlacementError::SourceAlreadyUsed);
        }
        self.mapping.configure(placement)
    }

    /// Replaces a poisoned mapping. A failed re-reserve can be retried without
    /// re-releasing the original address. Alignment summaries use the new base.
    pub fn try_reset_placement(&mut self) -> Result<(), VmPlacementError> {
        if self.reserved_free_pages() != self.pages.len() {
            return Err(VmPlacementError::SourceAlreadyUsed);
        }
        let base = self.mapping.reset(self.page_size)?;
        self.pages.reset(base.addr().get() / self.page_size);
        self.cursor = 0;
        self.due = false;
        self.last_failure = None;
        Ok(())
    }

    /// Explicit diagnostic query, not a prediction of future locality.
    pub fn query_placement(&self, address: NonNull<u8>) -> Result<usize, VmPlacementQueryError> {
        self.mapping.query(address, self.page_size)
    }

    /// Current status of the address range.
    pub fn mapping_state(&self) -> MappingState {
        self.mapping.state()
    }

    /// Current reservation size, or a conservative upper limit after ownership loss.
    pub fn reserved_bytes(&self) -> usize {
        if self.mapping_state() == MappingState::OwnershipLost {
            self.pages.len() * self.page_size
        } else {
            self.mapping.reserved()
        }
    }

    /// Exact reserved size, unavailable after an unknown unmap.
    pub fn confirmed_reserved_bytes(&self) -> Option<usize> {
        (self.mapping_state() != MappingState::OwnershipLost).then(|| self.reserved_bytes())
    }

    /// Logical metadata snapshot by reference. After a lost unmap it is historical only.
    pub fn page_states(&self) -> PageStates<'_> {
        self.pages.view()
    }

    /// Source activation, never an RSS estimate. An uncertain unmap also loses
    /// the lower bound even in the absence of individual uncertain pages.
    pub fn commit_bounds(&self) -> CommitBounds {
        let known = (self.counts.free + self.counts.leased) * self.page_size;
        CommitBounds {
            lower: if self.mapping_state() == MappingState::OwnershipLost {
                0
            } else {
                known
            },
            upper: known + self.counts.uncertain * self.page_size,
        }
    }

    /// Exact activation in bytes, unavailable while any transition is uncertain.
    pub fn committed_bytes(&self) -> Option<usize> {
        (self.mapping_state() != MappingState::OwnershipLost && self.counts.uncertain == 0)
            .then_some((self.counts.free + self.counts.leased) * self.page_size)
    }

    /// Current pages owned by whole leases, not the number of leases.
    pub const fn leased_pages(&self) -> usize {
        self.counts.leased
    }

    /// Current ordinary reclaim candidates.
    pub fn committed_free_pages(&self) -> usize {
        if self.mapping.live() {
            self.counts.free
        } else {
            0
        }
    }

    /// Pages isolated after an uncertain batch outcome.
    pub fn quarantined_pages(&self) -> usize {
        if self.mapping.live() {
            self.counts.uncertain
        } else {
            0
        }
    }

    /// Whole leases, irrespective of their span.
    pub fn active_leases(&self) -> usize {
        self.mapping.leases()
    }

    /// Whether explicit watermark maintenance is due.
    pub fn purge_due(&self) -> bool {
        self.due && self.mapping.live()
    }

    /// Latest failed page operation on this mapping, independent of later successes.
    pub const fn last_failure(&self) -> Option<BatchFailure> {
        self.last_failure
    }

    /// Cumulative batch calls, failure evidence and stable page high-water marks.
    #[cfg(feature = "diagnostics")]
    pub const fn activity(&self) -> VmActivity {
        self.activity.snapshot()
    }

    /// Cumulative search and refresh work. Not part of the default implementation.
    #[cfg(feature = "diagnostics")]
    pub fn index_stats(&self) -> PageIndexStats {
        self.pages.index_stats()
    }

    /// Longest rentable run at a byte alignment. May scan the table for an unindexed alignment.
    #[cfg(feature = "diagnostics")]
    pub fn longest_run_pages(&self, alignment: usize) -> Option<usize> {
        (alignment.is_power_of_two() && self.mapping.live())
            .then(|| self.pages.longest_run((alignment / self.page_size).max(1)))
    }

    fn reserved_free_pages(&self) -> usize {
        self.pages.len() - self.counts.free - self.counts.leased - self.counts.uncertain
    }

    fn update_due(&mut self) {
        #[cfg(feature = "diagnostics")]
        self.activity
            .observe(self.counts.free, self.counts.uncertain);
        if let PurgePolicy::Watermarks { low, high } = self.options.purge {
            if self.counts.free >= high {
                self.due = true
            } else if self.counts.free <= low {
                self.due = false
            }
        }
    }

    /// A confirmed close invalidates the handle for further acquisitions. A known
    /// failure leaves it available for retry; an uncertain failure permanently seals it.
    pub fn try_close(&mut self) -> Result<(), VmError> {
        self.mapping.close()?;
        self.counts = Counts::default();
        self.pages.reset(0);
        self.cursor = 0;
        self.due = false;
        Ok(())
    }

    /// Consumes the source, returning the full storage input or a retained owner.
    pub fn try_into_metadata(mut self) -> VmFinish<'m, Self> {
        match self.try_close() {
            Ok(()) => VmFinish::Closed(self.pages.into_metadata()),
            Err(VmError::OwnershipLost) => VmFinish::Lost {
                reserved_upper: self.reserved_bytes(),
                committed_upper: self.commit_bounds().upper,
                metadata: self.pages.into_metadata(),
            },
            Err(error) => VmFinish::Retry {
                source: self,
                error,
            },
        }
    }

    fn page_address(&self, index: usize) -> Option<NonNull<u8>> {
        let base = self.mapping.base()?;
        let offset = index.checked_mul(self.page_size)?;
        if offset >= self.mapping.reserved() {
            return None;
        }
        // Some destinations are reserved but not yet accessible. Preserve
        // provenance without requiring a committed Rust allocation at this point.
        NonNull::new(base.as_ptr().wrapping_add(offset))
    }

    fn backend_error(operation: VmOperation) -> SourceError {
        SourceError::Backend {
            domain: VM_BACKEND_DOMAIN,
            code: operation.source_error_code(),
        }
    }

    fn fits_if_repaired(&self, count: usize, align: usize) -> bool {
        let Some(base) = self.mapping.base() else {
            return false;
        };
        let phase = (base.addr().get() / self.page_size).wrapping_neg() & (align - 1);
        let mut start = phase;
        while start <= self.pages.len() && count <= self.pages.len() - start {
            let Some(obstacle) =
                (start..start + count).find(|&i| self.pages.get(i) == PageState::Leased)
            else {
                return true;
            };
            let next = obstacle + 1;
            start = next + (phase.wrapping_sub(next) & (align - 1));
        }
        false
    }

    fn backend_batch(
        mapping: &Reservation<'_, P>,
        page_size: usize,
        page_count: usize,
        operation: VmOperation,
        range: Range<usize>,
    ) -> Result<(), (usize, usize)> {
        let Some(ptr) = mapping.base().and_then(|b| {
            let offset = range.start.checked_mul(page_size)?;
            if offset >= mapping.reserved() {
                return None;
            }
            NonNull::new(b.as_ptr().wrapping_add(offset))
        }) else {
            return Err((0, 0));
        };
        let n = range.len();
        if n == 0 || range.end > page_count {
            return Err((0, 0));
        }
        let bytes = n * page_size;
        let backend = mapping.backend();
        let outcome = if operation == VmOperation::Decommit {
            // SAFETY: Both purge paths re-check exactly this nonempty C span.
            unsafe { backend.decommit(ptr, bytes, n) }
        } else {
            // SAFETY: Activation and repair pass only validated R or Q subranges.
            unsafe { backend.commit(ptr, bytes, n) }
        };
        match outcome {
            BatchResult::Complete => Ok(()),
            BatchResult::Failed {
                confirmed,
                uncertain,
            } if confirmed <= n && uncertain <= n - confirmed => Err((confirmed, uncertain)),
            // Invalid evidence cannot authorize publication or debit reduction.
            BatchResult::Failed { .. } => Err((0, n)),
        }
    }

    fn batch(&mut self, operation: VmOperation, range: Range<usize>) -> Result<(), (usize, usize)> {
        #[cfg(feature = "diagnostics")]
        let n = range.len();
        let result = Self::backend_batch(
            &self.mapping,
            self.page_size,
            self.pages.len(),
            operation,
            range,
        );
        #[cfg(feature = "diagnostics")]
        self.activity.batch(operation, n, result);
        result
    }

    fn record_failure(
        &mut self,
        operation: VmOperation,
        attempt: Range<usize>,
        completed_pages: usize,
        uncertain_pages: usize,
    ) {
        self.last_failure = Some(BatchFailure {
            operation,
            start: attempt.start,
            attempted_pages: attempt.len(),
            completed_pages,
            uncertain_pages,
            bounds: self.commit_bounds(),
        });
    }

    // The backend is sealed and non-reentrant. Defer metadata publication across
    // consecutive calls; the processed free prefix consists entirely of known C
    // pages. One refresh suffices, even if the request interleaves R and C.
    fn activate(&mut self, target: Range<usize>, reserved: usize) -> Result<(), ActivationError> {
        let unit = self.page_size;
        let mut pending = self
            .mapping
            .budget()
            .try_hold(BudgetCharge::vm(0, reserved * unit, 0))
            .map_err(ActivationError::denied)?;
        pending.mark_started();
        let mut cursor = target.start;
        let mut confirmed = 0;
        while cursor < target.end {
            cursor = self
                .pages
                .run_end(cursor..target.end, PageState::CommittedFree);
            if cursor == target.end {
                break;
            }
            let end = self
                .pages
                .run_end(cursor..target.end, PageState::ReservedFree);
            while cursor < end {
                let stop = cursor + self.options.max_batch_pages.min(end - cursor);
                let result = Self::backend_batch(
                    &self.mapping,
                    unit,
                    self.pages.len(),
                    VmOperation::Commit,
                    cursor..stop,
                );
                #[cfg(feature = "diagnostics")]
                self.activity
                    .batch(VmOperation::Commit, stop - cursor, result);
                if let Err((prefix, unknown)) = result {
                    confirmed += prefix;
                    let cut = cursor + prefix;
                    if cut > target.start {
                        self.pages.set(target.start..cut, PageState::CommittedFree)
                    }
                    if unknown != 0 {
                        self.pages.set(cut..cut + unknown, PageState::Quarantined)
                    }
                    self.counts.free += confirmed;
                    self.counts.uncertain += unknown;
                    pending.settle(
                        BudgetCharge::vm(0, confirmed * unit, 0),
                        BudgetCharge::vm(0, unknown * unit, 0),
                    );
                    self.mapping.activated(confirmed * unit, unknown * unit);
                    self.update_due();
                    self.record_failure(VmOperation::Commit, cursor..stop, confirmed, unknown);
                    return Err(ActivationError::backend(confirmed * unit, unknown * unit));
                }
                confirmed += stop - cursor;
                cursor = stop;
            }
        }
        self.pages.set(target, PageState::CommittedFree);
        self.counts.free += confirmed;
        pending.commit(BudgetCharge::vm(0, confirmed * unit, 0));
        self.mapping.activated(confirmed * unit, 0);
        Ok(())
    }

    // A repair can never mint a new reservation or authorize an operation on L.
    fn transition(
        &mut self,
        span: Range<usize>,
        completed: usize,
        repair: bool,
    ) -> Result<(), usize> {
        let operation = if repair {
            VmOperation::Repair
        } else {
            VmOperation::Decommit
        };
        let outcome = self.batch(operation, span.clone());
        let (prefix, unknown) = match outcome {
            Ok(()) => (span.len(), 0),
            Err(parts) => parts,
        };
        let cut = span.start + prefix;
        if prefix != 0 {
            if repair {
                self.pages.set(span.start..cut, PageState::CommittedFree);
                self.counts.uncertain -= prefix;
                self.counts.free += prefix;
            } else {
                self.pages.set(span.start..cut, PageState::ReservedFree);
                self.counts.free -= prefix;
            }
        }
        if !repair && unknown != 0 {
            self.pages.set(cut..cut + unknown, PageState::Quarantined);
            self.counts.free -= unknown;
            self.counts.uncertain += unknown;
        }
        if repair {
            self.mapping.repaired(prefix * self.page_size);
        } else {
            self.mapping
                .discarded(prefix * self.page_size, unknown * self.page_size);
        }
        self.update_due();
        if outcome.is_err() {
            self.record_failure(operation, span, completed + prefix, unknown);
            return Err(prefix);
        }
        Ok(())
    }

    /// Decommits up to the rounded target from lowest addresses, independently
    /// of watermarks. An error includes only confirmed progress.
    pub fn try_decommit_free(
        &mut self,
        target_bytes: usize,
    ) -> Result<ReclaimReport, ReclaimError> {
        let mut done = 0;
        let mut calls = 0;
        let mut next = 0;
        let target = target_bytes.div_ceil(self.page_size).min(self.counts.free);
        if self.mapping_state() == MappingState::OwnershipLost {
            return Err(ReclaimError::new(
                ReclaimReport::lost(self.commit_bounds()),
                VmError::OwnershipLost,
            ));
        }
        if !self.mapping.live() {
            return Err(ReclaimError::new(
                ReclaimReport::new(0, self.commit_bounds(), 0),
                VmError::Unavailable,
            ));
        }
        while done < target {
            let Some(start) = self.pages.next(next, PageState::CommittedFree) else {
                break;
            };
            let limit = (target - done)
                .min(self.options.max_batch_pages)
                .min(self.pages.len() - start);
            next = self
                .pages
                .run_end(start..start + limit, PageState::CommittedFree);
            calls += 1;
            if let Err(prefix) = self.transition(start..next, done, false) {
                let report = ReclaimReport::new(
                    (done + prefix) * self.page_size,
                    self.commit_bounds(),
                    calls,
                );
                return Err(
                    ReclaimError::new(report, VmError::Backend(VmOperation::Decommit))
                        .with_quarantine(
                            self.last_failure
                                .map_or(0, |r| r.uncertain_pages * self.page_size),
                        ),
                );
            }
            done += next - start;
        }
        Ok(ReclaimReport::new(
            done * self.page_size,
            self.commit_bounds(),
            calls,
        ))
    }

    /// Performs one bounded, circular purge from the saved cursor. Never invoked by release.
    pub fn try_purge_step(
        &mut self,
        limits: PurgeLimits,
    ) -> Result<MaintenanceReport, MaintenanceError> {
        self.step(0..self.pages.len(), limits, false)
    }

    /// Re-establishes writability for isolated pages in a half-open page range.
    /// No old content or zero fill is promised. Does not visit other mappings or leases.
    pub fn try_repair(
        &mut self,
        range: Range<usize>,
        limits: PurgeLimits,
    ) -> Result<MaintenanceReport, MaintenanceError> {
        self.step(range, limits, true)
    }

    /// Reactivates isolated pages, up to the rounded byte target, without charging them twice.
    pub fn try_reactivate_quarantined(
        &mut self,
        target_bytes: usize,
    ) -> Result<usize, ActivationError> {
        repair_bytes(
            self.try_repair(
                0..self.pages.len(),
                PurgeLimits {
                    max_pages: target_bytes.div_ceil(self.page_size),
                    max_calls: usize::MAX,
                    max_checks: usize::MAX,
                },
            ),
            self.page_size,
        )
    }

    fn step(
        &mut self,
        range: Range<usize>,
        limits: PurgeLimits,
        repair: bool,
    ) -> Result<MaintenanceReport, MaintenanceError> {
        let mut report = MaintenanceReport {
            stop: StepStop::NoEligible,
            checked_units: 0,
            calls: 0,
            completed_pages: 0,
            next_page: if repair { range.start } else { self.cursor },
            committed_free_pages: self.committed_free_pages(),
            quarantined_pages: self.quarantined_pages(),
        };
        if !self.mapping.live() || range.end > self.pages.len() || range.start > range.end {
            report.stop = StepStop::Unavailable;
            return Err(MaintenanceError {
                error: if self.mapping.live() {
                    VmError::InvalidOptions
                } else {
                    VmError::Unavailable
                },
                completed: report,
            });
        }
        let mut target = limits.max_pages;
        if !repair && let PurgePolicy::Watermarks { low, .. } = self.options.purge {
            if !self.due {
                report.stop = StepStop::NotDue;
                return Ok(report);
            }
            target = target.min(self.counts.free - low);
        }
        let wanted = if repair {
            PageState::Quarantined
        } else {
            PageState::CommittedFree
        };
        let mut left = range.len();
        while left != 0 {
            if report.completed_pages == target
                || report.calls == limits.max_calls
                || report.checked_units == limits.max_checks
            {
                report.stop = StepStop::BudgetExhausted;
                break;
            }
            if (repair && self.counts.uncertain == 0) || (!repair && self.counts.free == 0) {
                break;
            }
            let mut pos = report.next_page;
            let end = pos + left.min(range.end - pos);
            let first = pos;
            let unit_end = |page: usize| {
                if self.indexed {
                    end.min((page | 63) + 1)
                } else {
                    page + 1
                }
            };
            let mut start = None;
            while pos < end && report.checked_units < limits.max_checks {
                let stop = unit_end(pos);
                report.checked_units += 1;
                if let Some(found) = self.pages.next_in(pos..stop, wanted) {
                    start = Some(found);
                    break;
                }
                pos = stop;
            }
            if let Some(found) = start {
                let limit = found
                    + (target - report.completed_pages)
                        .min(self.options.max_batch_pages)
                        .min(end - found);
                pos = found;
                loop {
                    // The first leaf was charged when looking for a candidate.
                    let stop = unit_end(pos).min(limit);
                    pos = self.pages.run_end(pos..stop, wanted);
                    if pos != stop || pos == limit || report.checked_units == limits.max_checks {
                        break;
                    }
                    report.checked_units += 1;
                }
            }
            left -= pos - first;
            report.next_page = if !repair && pos == range.end { 0 } else { pos };
            if !repair {
                self.cursor = report.next_page
            }
            let Some(start) = start else { continue };
            report.calls += 1;
            let result = self.transition(start..pos, report.completed_pages, repair);
            report.committed_free_pages = self.counts.free;
            report.quarantined_pages = self.counts.uncertain;
            if let Err(prefix) = result {
                report.completed_pages += prefix;
                report.stop = StepStop::BackendFailure;
                return Err(MaintenanceError {
                    error: VmError::Backend(if repair {
                        VmOperation::Repair
                    } else {
                        VmOperation::Decommit
                    }),
                    completed: report,
                });
            }
            report.completed_pages += pos - start;
        }
        if report.completed_pages == target && target > 0 {
            report.stop = if !repair
                && matches!(self.options.purge,PurgePolicy::Watermarks{low,..} if low==self.counts.free)
            {
                StepStop::BelowLow
            } else {
                StepStop::TargetMet
            };
        }
        Ok(report)
    }
}

fn repair_bytes(
    result: Result<MaintenanceReport, MaintenanceError>,
    unit: usize,
) -> Result<usize, ActivationError> {
    result
        .map(|r| r.completed_pages * unit)
        .map_err(|e| ActivationError::backend(e.completed.completed_pages * unit, 0))
}

impl<P: BudgetPort<Vm>> VmSource<'_, P> {
    /// Acquires a whole aligned extent, preserving detailed budget and activation failures.
    pub fn try_acquire_detailed(
        &mut self,
        request: AllocRequest,
    ) -> Result<Extent, ActivationError> {
        match self.mapping_state() {
            MappingState::Ready | MappingState::Configured => {}
            MappingState::VacantAfterReset => {
                return Err(ActivationError::new(Self::backend_error(
                    VmOperation::Reserve,
                )));
            }
            MappingState::Poisoned => {
                return Err(ActivationError::new(Self::backend_error(
                    VmOperation::SetPlacement,
                )));
            }
            MappingState::Closed | MappingState::OwnershipLost => {
                return Err(ActivationError::new(Self::backend_error(
                    VmOperation::Release,
                )));
            }
        }
        let size = request.layout().size();
        let alignment = request.layout().align();
        let shift = self.page_size.trailing_zeros();
        let count = ((size - 1) >> shift) + 1;
        let bytes = count
            .checked_mul(self.page_size)
            .filter(|n| *n != 0 && *n <= isize::MAX as usize)
            .ok_or_else(|| ActivationError::new(SourceError::Unsupported))?;
        let step = (alignment >> shift).max(1);
        // With no obstacles, page zero is the first page-aligned candidate.
        // Preflight still reads the authoritative states, even on this shortcut.
        let first = if step == 1
            && self.counts.leased == 0
            && self.counts.uncertain == 0
            && count <= self.pages.len()
        {
            Some(0)
        } else {
            self.pages.find(count, step)
        };
        let Some(start) = first else {
            return Err(ActivationError::new(
                if self.counts.uncertain != 0 && self.fits_if_repaired(count, step) {
                    Self::backend_error(VmOperation::Repair)
                } else {
                    SourceError::Exhausted
                },
            ));
        };
        let end = start
            .checked_add(count)
            .filter(|&n| n <= self.pages.len())
            .ok_or_else(|| ActivationError::new(SourceError::Unsupported))?;
        let base = self
            .page_address(start)
            .filter(|ptr| ptr.addr().get().is_multiple_of(alignment))
            .ok_or_else(|| ActivationError::new(SourceError::Unsupported))?;
        let reserved = if self.counts.free >= count
            && self.pages.run_end(start..end, PageState::CommittedFree) == end
        {
            0
        } else {
            self.pages
                .count_reserved(start..end)
                .ok_or_else(|| ActivationError::new(SourceError::Unsupported))?
        };
        if reserved != 0 {
            self.activate(start..end, reserved)?
        }
        // SAFETY: The original mapping pointer retains provenance. Bounds, true
        // alignment and exclusivity were verified before touching the backend.
        let extent = unsafe { Extent::from_raw_parts(base, bytes, alignment) }
            .map_err(|_| ActivationError::new(SourceError::Unsupported))?;
        self.pages.set(start..end, PageState::Leased);
        self.counts.free -= count;
        self.counts.leased += count;
        self.mapping.add_lease();
        self.update_due();
        Ok(extent)
    }
}

// SAFETY: A successful extent is exactly the maximum page-rounded request length.
unsafe impl<P: BudgetPort<Vm>> BoundedExtentSource for VmSource<'_, P> {
    fn max_extent_len(&self, request: AllocRequest) -> Result<usize, SourceError> {
        request
            .layout()
            .size()
            .div_ceil(self.page_size)
            .checked_mul(self.page_size)
            .filter(|&n| n <= isize::MAX as usize)
            .ok_or(SourceError::Unsupported)
    }
}

// SAFETY: A lease is published only after full activation of its exact range.
unsafe impl<P: BudgetPort<Vm>> ExtentSource for VmSource<'_, P> {
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError> {
        self.try_acquire_detailed(request)
            .map_err(ActivationError::error)
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        let Some(base) = self.mapping.base() else {
            return;
        };
        let Some(offset) = extent.base().addr().get().checked_sub(base.addr().get()) else {
            return;
        };
        if (offset | extent.len()) & (self.page_size - 1) != 0 {
            return;
        }
        let shift = self.page_size.trailing_zeros();
        let start = offset >> shift;
        let count = extent.len() >> shift;
        let Some(end) = start.checked_add(count) else {
            return;
        };
        if self.mapping.leases() == 0
            || end > self.pages.len()
            || self.pages.run_end(start..end, PageState::Leased) != end
        {
            return;
        }
        // Only the unsafe caller can establish that this is one original lease,
        // rather than a splice of individually leased adjacent ranges.
        self.pages.set(start..end, PageState::CommittedFree);
        self.counts.leased -= count;
        self.counts.free += count;
        self.mapping.return_lease();
        self.update_due();
    }
}

// SAFETY: Explicit discard only visits confirmed free pages.
unsafe impl<P: BudgetPort<Vm>> ReclaimFree for VmSource<'_, P> {
    type Report = ReclaimReport;
    type Error = ReclaimError;

    fn try_reclaim_free(&mut self, target: usize) -> Result<Self::Report, Self::Error> {
        self.try_decommit_free(target)
    }
}

// SAFETY: A limited purge uses precisely the same C-only transition.
unsafe impl<P: BudgetPort<Vm>> PurgeStep for VmSource<'_, P> {
    type Limits = PurgeLimits;
    type Report = MaintenanceReport;
    type Error = MaintenanceError;

    fn try_purge_step(&mut self, limits: Self::Limits) -> Result<Self::Report, Self::Error> {
        Self::try_purge_step(self, limits)
    }
}

impl<P: BudgetPort<Vm>> Inspect for VmSource<'_, P> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let known = self.mapping_state() != MappingState::OwnershipLost;
        let node = output.push_node(
            "allocx-vm::VmSource",
            None,
            parent,
            MemoryStats::from_parts(MemoryStatsParts {
                source_reserved_bytes: known.then_some(self.reserved_bytes()),
                source_committed_bytes: self.committed_bytes(),
                ..MemoryStatsParts::default()
            }),
        );
        let Some(node) = node else { return };
        let bounds = self.commit_bounds();
        #[cfg(feature = "inspect-ext")]
        if output.diagnostic_report().is_some() {
            self.export(output, node);
        }
        for (name, value) in [
            ("allocx-vm::page_size", self.page_size),
            (
                "allocx-vm::reserved_free_pages",
                if self.mapping.base().is_some() {
                    self.reserved_free_pages()
                } else {
                    0
                },
            ),
            (
                "allocx-vm::committed_free_pages",
                self.committed_free_pages(),
            ),
            ("allocx-vm::leased_pages", self.counts.leased),
            ("allocx-vm::quarantined_pages", self.quarantined_pages()),
            ("allocx-vm::commit_lower", bounds.lower),
            ("allocx-vm::commit_upper", bounds.upper),
            ("allocx-vm::active_leases", self.active_leases()),
            ("allocx-vm::purge_due", usize::from(self.purge_due())),
            ("allocx-vm::ownership_lost", usize::from(!known)),
        ] {
            let _ = output.push_counter(node, name, value, false);
        }
    }
}

#[cfg(all(test, not(miri)))]
mod native {
    use core::alloc::Layout;

    use crate::{PageState, VmError, VmMetadata, VmSource};
    use allocx_core::{AllocRequest, Inspect, InspectOutput};
    use allocx_source::ExtentSource;

    fn test_source<'metadata>(metadata: &'metadata mut [PageState]) -> VmSource<'metadata> {
        match VmSource::try_new(8 * 1024 * 1024, metadata) {
            Ok(source) => source,
            Err(error) => panic!("test VM source construction failed: {}", error.error()),
        }
    }

    #[test]
    fn failed_construction_returns_the_original_metadata() {
        let mut metadata = [PageState::Leased; 1];
        let error = match VmSource::try_new(1024 * 1024, &mut metadata) {
            Ok(_) => panic!("undersized metadata unexpectedly succeeded"),
            Err(error) => error,
        };
        assert!(matches!(
            error.error(),
            VmError::MetadataTooSmall {
                required_pages: 2..,
                available_pages: 1
            }
        ));
        assert_eq!(
            match error.into_metadata() {
                VmMetadata::Flat(table) => table[0],
                _ => panic!("wrong storage"),
            },
            PageState::Leased
        );
    }

    #[test]
    fn leases_commit_alignment_reclaim_and_active_close_are_safe() {
        let mut metadata = [PageState::ReservedFree; 4096];
        let mut source = test_source(&mut metadata);
        let page_size = source.page_size();
        let extent = match source.try_acquire(
            AllocRequest::try_new(
                Layout::from_size_align(page_size + 1, page_size * 2)
                    .unwrap_or_else(|_| panic!("test layout must be valid")),
            )
            .unwrap_or_else(|_| panic!("test request must be valid")),
        ) {
            Ok(extent) => extent,
            Err(error) => panic!("aligned extent acquisition failed: {error}"),
        };
        assert_eq!(extent.base().as_ptr() as usize % (page_size * 2), 0);
        assert_eq!(source.leased_pages(), 2);
        let extent_base = extent.base();
        unsafe { extent_base.as_ptr().write(0x5a) };
        assert_eq!(unsafe { extent_base.as_ptr().read() }, 0x5a);

        let report = source
            .try_decommit_free(page_size)
            .unwrap_or_else(|error| panic!("live pages were not protected: {error}"));
        assert_eq!(report.bytes_decommitted(), 0);
        assert_eq!(report.committed_bytes_remaining(), Some(page_size * 2));

        let error = match source.try_close() {
            Ok(()) => panic!("a live lease must prevent close"),
            Err(error) => error,
        };
        assert_eq!(error, VmError::ActiveLeases(1));
        unsafe { source.release_extent(extent) };
        assert_eq!(source.committed_free_pages(), 2);

        let report = source
            .try_decommit_free(page_size * 2)
            .unwrap_or_else(|error| panic!("free-page decommit failed: {error}"));
        assert_eq!(report.bytes_decommitted(), page_size * 2);
        assert_eq!(report.committed_bytes_remaining(), Some(0));
        assert!(
            source
                .page_states()
                .iter()
                .all(|state| state == PageState::ReservedFree)
        );
        let restored = match source.try_acquire(request_for_inspect(page_size * 2)) {
            Ok(extent) => extent,
            Err(error) => panic!("extent reacquisition after decommit failed: {error}"),
        };
        assert_eq!(unsafe { restored.base().as_ptr().read() }, 0);
        unsafe { source.release_extent(restored) };
        assert!(source.try_close().is_ok());
    }

    #[test]
    fn inspect_exposes_reservation_commit_and_lease_state() {
        let mut metadata = [PageState::ReservedFree; 4096];
        let mut source = test_source(&mut metadata);
        let request = request_for_inspect(source.page_size());
        let extent = match source.try_acquire(request) {
            Ok(extent) => extent,
            Err(error) => panic!("test acquisition failed: {error}"),
        };
        let mut nodes = [None; 1];
        let mut counters = [None; 4];
        let mut output = InspectOutput::new(&mut nodes, &mut counters)
            .unwrap_or_else(|_| panic!("empty inspect buffers were rejected"));
        source.inspect(&mut output, None);
        assert_eq!(output.report().counters_written(), 4);
        assert_eq!(
            output.nodes()[0].as_ref().map(|node| node.component()),
            Some("allocx-vm::VmSource")
        );
        unsafe { source.release_extent(extent) };
    }

    #[test]
    fn dropping_a_source_with_a_live_lease_keeps_the_pointer_mapped() {
        let mut metadata = [PageState::ReservedFree; 16];
        let mut source = match VmSource::try_new(1, &mut metadata) {
            Ok(source) => source,
            Err(error) => panic!("small VM source construction failed: {}", error.error()),
        };
        let extent = match source.try_acquire(request_for_inspect(1)) {
            Ok(extent) => extent,
            Err(error) => panic!("small extent acquisition failed: {error}"),
        };
        let pointer = extent.base();
        unsafe { pointer.as_ptr().write(0xa5) };
        drop(source);
        assert_eq!(metadata[0], PageState::Leased);
        assert_eq!(unsafe { pointer.as_ptr().read() }, 0xa5);
    }

    fn request_for_inspect(size: usize) -> AllocRequest {
        AllocRequest::try_new(
            Layout::from_size_align(size, 1)
                .unwrap_or_else(|_| panic!("test layout must be valid")),
        )
        .unwrap_or_else(|_| panic!("test request must be valid"))
    }
}

#[cfg(feature = "inspect-ext")]
impl<P: BudgetPort<Vm>> VmSource<'_, P> {
    fn export(&self, out: &mut InspectOutput<'_>, node: InspectNodeIndex) {
        use crate::diag::*;
        use allocx_core::diagnostics::{Cost, Reading::*, Reason, Window::Node};
        let bounds = self.commit_bounds();
        out.record(
            node,
            &BOUNDS,
            Bounds {
                low: bounds.lower,
                high: bounds.upper,
            },
            Node,
        );
        if out.requested(&LONGEST, false) {
            if !self.mapping.live() {
                out.record(node, &LONGEST, Unavailable(Reason::InvalidState), Node);
            } else {
                let default = [self.page_size];
                let alignments = if out.alignments().is_empty() {
                    &default[..]
                } else {
                    out.alignments()
                };
                let mut rows = [(None, Exact(0)); 8];
                let mut missing = 0usize;
                for (i, &alignment) in alignments.iter().enumerate() {
                    let step = (alignment / self.page_size).max(1);
                    let value = self.pages.indexed_longest(step).map_or_else(
                        || {
                            missing += 1;
                            Unavailable(Reason::ScanDenied)
                        },
                        Exact,
                    );
                    rows[i] = (Some(alignment), value);
                }
                let cost = if missing == 0 {
                    Cost::Cheap
                } else {
                    missing
                        .checked_mul(self.pages.len())
                        .map_or(Cost::Unbounded, Cost::Scan)
                };
                let rows = &mut rows[..alignments.len()];
                if let Some(batch) = out.prepare(node, &LONGEST, rows.len(), cost) {
                    rows.sort_unstable_by_key(|r| r.0);
                    for (alignment, value) in rows.iter_mut() {
                        if matches!(value, Unavailable(_)) {
                            *value = Exact(
                                self.pages
                                    .longest_run((alignment.unwrap_or(1) / self.page_size).max(1)),
                            );
                        }
                    }
                    batch.write(rows, Node, allocx_core::diagnostics::Coverage::Whole);
                }
            }
        }
        let fields = [
            &COMMITS, &DECOMMITS, &REPAIRS, &FAILURES, &ISOLATED, &REPAIRED, &PEAK_FREE, &PEAK_Q,
        ];
        #[cfg(feature = "diagnostics")]
        {
            let a = self.activity();
            let vals = [
                a.commits,
                a.decommits,
                a.repairs,
                a.failures,
                a.isolated,
                a.repaired,
                a.peak_free,
                a.peak_quarantined,
            ];
            for (i, (def, v)) in fields.into_iter().zip(vals).enumerate() {
                out.record(
                    node,
                    def,
                    if i < 6 && self.activity.exceeded(i) {
                        Saturated
                    } else {
                        Exact(v)
                    },
                    Node,
                );
            }
            if let Some(batch) = out.prepare(node, &WIDTHS, 4, Cost::Cheap) {
                let rows: [_; 4] = core::array::from_fn(|i| {
                    (
                        Some(i),
                        if self.activity.exceeded(6 + i) {
                            Saturated
                        } else {
                            Exact(a.widths[i])
                        },
                    )
                });
                batch.write(&rows, Node, allocx_core::diagnostics::Coverage::Whole);
            }
        }
        #[cfg(not(feature = "diagnostics"))]
        for def in fields.into_iter().chain([&WIDTHS]) {
            out.record(node, def, Unavailable(Reason::Disabled), Node);
        }
    }
}
