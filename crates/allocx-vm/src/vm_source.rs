use core::{
    error::Error,
    fmt::{self, Display, Formatter},
    mem::size_of_val,
    ops::Range,
    ptr::NonNull,
};

use crate::{
    backend::{NativeBackend, PageResult, ReleaseResult, ReserveResult, VmBackend},
    protocol::{
        ActivationError, CommitBounds, PageState, ReclaimError, ReclaimReport, VM_BACKEND_DOMAIN,
        VmError, VmOperation, VmPlacement, VmPlacementError, VmPlacementKind,
        VmPlacementQueryError,
    },
};
use allocx_core::{
    AllocRequest, BudgetCharge, BudgetHold, BudgetPort, Inspect, InspectNodeIndex, InspectOutput,
    MemoryStats, MemoryStatsParts, Unmetered, Vm,
};
use allocx_source::{BoundedExtentSource, Extent, ExtentSource, ReclaimFree, SourceError};

#[cfg(test)]
use core::{
    alloc::Layout,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

/// A construction failure retaining the original page table and accounting port.
pub struct VmInitError<'metadata, P = Unmetered> {
    metadata: &'metadata mut [PageState],
    budget: P,
    error: VmError,
}

impl<'metadata, P> VmInitError<'metadata, P> {
    /// Returns the fixed construction error.
    pub const fn error(&self) -> VmError {
        self.error
    }

    /// Returns the unchanged metadata for another construction attempt.
    pub fn into_metadata(self) -> &'metadata mut [PageState] {
        self.metadata
    }

    /// Returns the unbound metadata and port. Failed mapping cleanup is not refunded.
    pub fn into_parts(self) -> (&'metadata mut [PageState], P) {
        (self.metadata, self.budget)
    }
}

impl<P> fmt::Debug for VmInitError<'_, P> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VmInitError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl<P> Display for VmInitError<'_, P> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.error, formatter)
    }
}

impl<P> Error for VmInitError<'_, P> {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Placement {
    Fresh,
    Configured,
    Poisoned,
}

/// A nonzero length without an address means an uncertain unmap. Never retry
/// on the old address: the kernel may already have given it to someone else.
#[derive(Clone, Copy)]
struct Mapping {
    base: Option<NonNull<u8>>,
    len: usize,
}

impl Mapping {
    const EMPTY: Self = Self { base: None, len: 0 };

    fn try_reserve(
        backend: &dyn VmBackend,
        page_size: usize,
        len: usize,
        table_bytes: usize,
        budget: &impl BudgetPort<Vm>,
    ) -> Result<Self, VmError> {
        let charge = BudgetCharge::vm(len, 0, table_bytes);
        let mut pending = budget.try_hold(charge).map_err(VmError::Budget)?;
        pending.mark_started();
        let base = match backend.reserve(len) {
            ReserveResult::Reserved(base) => base,
            ReserveResult::Failed => {
                pending.commit(BudgetCharge::ZERO);
                return Err(VmError::Backend(VmOperation::Reserve));
            }
            #[cfg(any(target_os = "linux", target_os = "android", test))]
            ReserveResult::Unknown => {
                pending.settle(BudgetCharge::ZERO, BudgetCharge::vm(len, 0, 0));
                return Err(VmError::Backend(VmOperation::Release));
            }
        };
        let address = base.as_ptr().addr();
        if address.checked_add(len).is_none() || !address.is_multiple_of(page_size) {
            // No table was bound. Only confirmed cleanup can cancel the mapping debt.
            let address_charge = BudgetCharge::vm(len, 0, 0);
            match backend.release(base, len) {
                ReleaseResult::Released => {
                    pending.commit(BudgetCharge::ZERO);
                    return Err(VmError::InvalidReservationSize);
                }
                ReleaseResult::Failed { uncertain: true } => {
                    pending.settle(BudgetCharge::ZERO, address_charge);
                }
                ReleaseResult::Failed { uncertain: false } => pending.commit(address_charge),
            }
            return Err(VmError::Backend(VmOperation::Release));
        }
        pending.commit(charge);
        Ok(Self {
            base: Some(base),
            len,
        })
    }

    fn address(self, offset: usize) -> Option<NonNull<u8>> {
        if offset >= self.len {
            return None;
        }
        let base = self.base?;
        // SAFETY: The checked offset is strictly inside this active reservation.
        Some(unsafe { base.add(offset) })
    }

    const fn exact(self) -> Option<usize> {
        if self.base.is_none() && self.len != 0 {
            None
        } else {
            Some(self.len)
        }
    }
}

/// A virtual address reservation whose page-state table is supplied by its caller.
///
/// The VM port meters the page-rounded mapping, the entire exclusively borrowed
/// page table and source-level activations, not physical residency. Keep its
/// ledger alive across sources if leaked or quarantined bytes must remain charged.
pub struct VmSource<'metadata, P: BudgetPort<Vm> = Unmetered> {
    mapping: Mapping,
    page_size: usize,
    metadata: &'metadata mut [PageState],
    active_leases: usize,
    backend: &'static dyn VmBackend,
    placement: Placement,
    budget: P,
}

/// An explicit close failure that retains the source owner for retry or inspection.
pub struct VmCloseError<'metadata, P: BudgetPort<Vm> = Unmetered> {
    source: VmSource<'metadata, P>,
    error: VmError,
}

impl<'metadata> VmSource<'metadata> {
    /// Reserves page-rounded virtual address space using caller-owned page metadata.
    ///
    /// Only Linux/Android x86_64/aarch64 and Windows x86_64 expose this type. A successful
    /// reservation does not promise resident or non-overcommitted memory.
    pub fn try_new(
        reservation_bytes: usize,
        metadata: &'metadata mut [PageState],
    ) -> Result<Self, VmInitError<'metadata>> {
        Self::try_new_budgeted(reservation_bytes, metadata, Unmetered)
    }

    /// Reports whether this target backend implements the exact policy semantics.
    pub fn supports_placement(kind: VmPlacementKind) -> bool {
        NativeBackend::instance().supports_placement(kind)
    }
}

impl<'metadata, P: BudgetPort<Vm>> VmSource<'metadata, P> {
    /// Admits V and page-table M together before reserving any address space.
    /// Reusing committed pages does not increase C. Admission failures are not
    /// reported as backend faults.
    ///
    /// ```
    /// use allocx_core::{AllocRequest, Vm};
    /// use allocx_quota::{Book, BudgetLimits};
    /// use allocx_source::ExtentSource;
    /// use allocx_vm::{PageState, VmSource};
    /// use core::alloc::Layout;
    ///
    /// let book = Book::<1>::new(BudgetLimits::unlimited().with_metadata(2));
    /// let mut states = [PageState::ReservedFree; 2];
    /// let mut vm = VmSource::try_new_budgeted(1, &mut states, book.bind::<Vm>().expect("port"))
    ///     .expect("mapping");
    /// let lease = vm.try_acquire(AllocRequest::try_new(Layout::new::<u8>()).expect("byte"))
    ///     .expect("one page");
    /// // SAFETY: This is the unique lease, with no derived blocks.
    /// unsafe { vm.release_extent(lease) };
    /// assert_eq!(book.snapshot().committed.held, vm.page_size());
    /// vm.try_decommit_free(1).expect("discard");
    /// assert_eq!(book.snapshot().committed.held, 0);
    /// assert_eq!(book.snapshot().reservation.held, vm.page_size());
    /// vm.try_close().expect("close");
    /// book.stop_admission();
    /// assert!(book.is_drained());
    /// ```
    pub fn try_new_budgeted(
        reservation_bytes: usize,
        metadata: &'metadata mut [PageState],
        budget: P,
    ) -> Result<Self, VmInitError<'metadata, P>> {
        Self::try_new_with_backend(
            reservation_bytes,
            metadata,
            NativeBackend::instance(),
            budget,
        )
    }

    pub(super) fn try_new_with_backend(
        reservation_bytes: usize,
        metadata: &'metadata mut [PageState],
        backend: &'static dyn VmBackend,
        budget: P,
    ) -> Result<Self, VmInitError<'metadata, P>> {
        let (mapping, page_size) =
            match Self::prepare(reservation_bytes, metadata, backend, &budget) {
                Ok(prepared) => prepared,
                Err(error) => {
                    return Err(VmInitError {
                        metadata,
                        budget,
                        error,
                    });
                }
            };
        metadata[..mapping.len / page_size].fill(PageState::ReservedFree);
        Ok(Self {
            mapping,
            page_size,
            metadata,
            active_leases: 0,
            backend,
            placement: Placement::Fresh,
            budget,
        })
    }

    fn prepare(
        reservation_bytes: usize,
        metadata: &[PageState],
        backend: &dyn VmBackend,
        budget: &P,
    ) -> Result<(Mapping, usize), VmError> {
        let page_size = backend
            .page_size()
            .filter(|size| size.is_power_of_two())
            .ok_or(VmError::InvalidPageSize)?;
        let len =
            Self::rounded(reservation_bytes, page_size).ok_or(VmError::InvalidReservationSize)?;
        let required_pages = len / page_size;
        if metadata.len() < required_pages {
            return Err(VmError::MetadataTooSmall {
                required_pages,
                available_pages: metadata.len(),
            });
        }
        Mapping::try_reserve(backend, page_size, len, size_of_val(metadata), budget)
            .map(|mapping| (mapping, page_size))
    }

    fn rounded(value: usize, page_size: usize) -> Option<usize> {
        value
            .checked_next_multiple_of(page_size)
            .filter(|len| *len != 0 && *len <= isize::MAX as usize)
    }

    /// Returns the operating system page size.
    pub const fn page_size(&self) -> usize {
        self.page_size
    }

    /// Installs policy while all pages are inactive and before their next activation or fault.
    pub fn try_configure_placement(
        &mut self,
        placement: VmPlacement<'_>,
    ) -> Result<(), VmPlacementError> {
        if self.placement == Placement::Poisoned {
            return Err(VmPlacementError::Backend);
        }
        if self.placement != Placement::Fresh || !self.inactive() {
            return Err(VmPlacementError::SourceAlreadyUsed);
        }
        let base = self.mapping.base.ok_or(VmPlacementError::Backend)?;
        if !self.backend.supports_placement(placement.kind()) {
            return Err(VmPlacementError::Unsupported);
        }
        if placement.kind() != VmPlacementKind::Default {
            self.placement = Placement::Poisoned;
            self.backend
                .configure_placement(base, self.mapping.len, placement)?;
        }
        self.placement = Placement::Configured;
        Ok(())
    }

    fn inactive(&self) -> bool {
        self.active_leases == 0
            && self
                .page_states()
                .iter()
                .all(|state| *state == PageState::ReservedFree)
    }

    /// Replaces a reservation after a failed policy call. A failed second
    /// reservation leaves no usable mapping and cannot publish an extent.
    pub fn try_reset_placement(&mut self) -> Result<(), VmPlacementError> {
        if self.placement != Placement::Poisoned || !self.inactive() {
            return Err(VmPlacementError::SourceAlreadyUsed);
        }
        let len = self.mapping.len;
        if self.mapping.len == 0 {
            return Err(VmPlacementError::SourceAlreadyUsed);
        }
        if !self.unmap() {
            return Err(VmPlacementError::Reset(VmOperation::Release));
        }
        // The original table stays bound across replacement; only V is reacquired.
        self.mapping =
            match Mapping::try_reserve(self.backend, self.page_size, len, 0, &self.budget) {
                Ok(mapping) => mapping,
                Err(VmError::Budget(reason)) => return Err(VmPlacementError::Budget(reason)),
                Err(VmError::Backend(VmOperation::Release)) => {
                    // The replacement failed validation and cleanup was not
                    // confirmed. Keep its V upper bound, never its invalid pointer.
                    self.mapping = Mapping { base: None, len };
                    return Err(VmPlacementError::Reset(VmOperation::Release));
                }
                Err(_) => return Err(VmPlacementError::Reset(VmOperation::Reserve)),
            };
        self.placement = Placement::Configured;
        Ok(())
    }

    /// Queries the current NUMA node for one page, when supported.
    pub fn query_placement(&self, address: NonNull<u8>) -> Result<usize, VmPlacementQueryError> {
        let base = self
            .mapping
            .base
            .ok_or(VmPlacementQueryError::Unavailable)?;
        let offset = address.as_ptr().addr().wrapping_sub(base.as_ptr().addr());
        if offset >= self.mapping.len {
            return Err(VmPlacementQueryError::Unavailable);
        }
        self.backend.query_placement(address, self.page_size)
    }

    /// Page-rounded address-space charge, including an uncertain release.
    pub const fn reserved_bytes(&self) -> usize {
        self.mapping.len
    }

    /// Returns None if an unmap may have taken effect.
    pub const fn confirmed_reserved_bytes(&self) -> Option<usize> {
        self.mapping.exact()
    }

    /// Returns immutable state for every page in the reservation.
    pub fn page_states(&self) -> &[PageState] {
        &self.metadata[..self.mapping.len / self.page_size]
    }

    /// Returns exact source-level activated bytes, or None with any quarantine.
    pub fn committed_bytes(&self) -> Option<usize> {
        self.commit_bounds().exact()
    }

    /// Returns confirmed and isolated activation bytes separately.
    pub fn commit_bounds(&self) -> CommitBounds {
        let mut active = 0;
        let mut isolated = 0;
        for state in self.page_states() {
            match state {
                PageState::CommittedFree | PageState::Leased => active += self.page_size,
                PageState::Quarantined => isolated += self.page_size,
                PageState::ReservedFree => {}
            }
        }
        CommitBounds::new(active, isolated)
    }

    /// Returns the number of pages held by live extent leases.
    pub fn leased_pages(&self) -> usize {
        self.page_states()
            .iter()
            .filter(|state| **state == PageState::Leased)
            .count()
    }

    /// Decommits only confirmed free pages. An ambiguous backend failure
    /// quarantines its page and preserves both C and all unrelated leases.
    pub fn try_decommit_free(
        &mut self,
        target_bytes: usize,
    ) -> Result<ReclaimReport, ReclaimError> {
        let mut done = 0;
        for page in 0..self.page_states().len() {
            if done >= target_bytes {
                break;
            }
            if self.metadata[page] != PageState::CommittedFree {
                continue;
            }
            let Some(address) = self.mapping.address(page * self.page_size) else {
                return Err(self.reclaim_error(done, 0));
            };
            let charge = BudgetCharge::vm(0, self.page_size, 0);
            match self.backend.decommit(address, self.page_size) {
                PageResult::Complete => {
                    self.metadata[page] = PageState::ReservedFree;
                    // SAFETY: This one confirmed free activation was just discarded.
                    unsafe { self.budget.release(charge) };
                    done += self.page_size;
                }
                PageResult::Failed { uncertain } => {
                    if uncertain {
                        self.metadata[page] = PageState::Quarantined;
                        // SAFETY: This page was confirmed active; no previous transfer.
                        unsafe { self.budget.quarantine(charge) };
                    }
                    return Err(
                        self.reclaim_error(done, if uncertain { self.page_size } else { 0 })
                    );
                }
            }
        }
        Ok(ReclaimReport::new(done, self.commit_bounds()))
    }

    fn reclaim_error(&self, done: usize, isolated: usize) -> ReclaimError {
        ReclaimError::decommit(ReclaimReport::new(done, self.commit_bounds()), isolated)
    }

    /// Explicitly reestablishes writability for at most the rounded target
    /// of isolated pages in a known mapping. This reuses, never refunds, C.
    /// Failure preserves isolation for the unsuccessful and unvisited suffix.
    pub fn try_reactivate_quarantined(
        &mut self,
        target_bytes: usize,
    ) -> Result<usize, ActivationError> {
        let mut done = 0;
        for page in 0..self.page_states().len() {
            if done >= target_bytes {
                break;
            }
            if self.metadata[page] != PageState::Quarantined {
                continue;
            }
            let Some(address) = self.mapping.address(page * self.page_size) else {
                return Err(ActivationError::new(Self::backend_error(
                    VmOperation::Release,
                )));
            };
            if self.backend.commit(address, self.page_size) != PageResult::Complete {
                return Err(ActivationError::backend(done, 0));
            }
            self.metadata[page] = PageState::CommittedFree;
            // SAFETY: These unsettled bytes now have an explicit activation confirmation.
            unsafe {
                self.budget
                    .resolve(BudgetCharge::vm(0, self.page_size, 0), true)
            };
            done += self.page_size;
        }
        Ok(done)
    }

    /// Releases the reservation if no extent lease is live. A known retained
    /// mapping may be retried. An ambiguous release permanently retires the address.
    pub fn try_close(mut self) -> Result<(), VmCloseError<'metadata, P>> {
        let lease_count = self.active_leases;
        if lease_count != 0 {
            return Err(VmCloseError {
                source: self,
                error: VmError::ActiveLeases(lease_count),
            });
        }
        if !self.unmap() {
            return Err(VmCloseError {
                source: self,
                error: VmError::Backend(VmOperation::Release),
            });
        }
        Ok(())
    }

    fn unmap(&mut self) -> bool {
        let Some(base) = self.mapping.base else {
            return self.mapping.len == 0;
        };
        let len = self.mapping.len;
        let bounds = self.commit_bounds();
        let active = BudgetCharge::vm(len, bounds.known_active_bytes(), 0);
        let pages = &mut self.metadata[..len / self.page_size];
        match self.backend.release(base, len) {
            ReleaseResult::Released => {
                self.mapping = Mapping::EMPTY;
                pages.fill(PageState::ReservedFree);
                // SAFETY: Whole-mapping release also extinguishes every activation,
                // including any whose earlier activation or discard was uncertain.
                unsafe {
                    self.budget.release(active);
                    if bounds.quarantined_bytes() != 0 {
                        self.budget
                            .resolve(BudgetCharge::vm(0, bounds.quarantined_bytes(), 0), false);
                    }
                }
                true
            }
            ReleaseResult::Failed { uncertain } => {
                if uncertain {
                    self.mapping.base = None;
                    for page in pages {
                        if *page == PageState::CommittedFree {
                            *page = PageState::Quarantined;
                        }
                    }
                    // SAFETY: The old V and known C are each still charged, and
                    // prior uncertain C is deliberately excluded from the transfer.
                    unsafe { self.budget.quarantine(active) };
                }
                false
            }
        }
    }

    fn find_run(&self, pages: usize, alignment: usize) -> Option<(Range<usize>, usize)> {
        let states = self.page_states();
        let limit = states.len().checked_sub(pages)?;
        let base = self.mapping.base?.as_ptr().addr();
        let mut start = 0;
        while start <= limit {
            // Reservation validation proves base + len does not wrap. Skip
            // directly to the next aligned page when over-alignment requires it.
            let next = (base + start * self.page_size).checked_next_multiple_of(alignment)?;
            start = (next - base) / self.page_size;
            if start > limit {
                return None;
            }
            let end = start + pages;
            let mut activation = 0;
            let mut index = start;
            while index < end {
                match states[index] {
                    PageState::Leased | PageState::Quarantined => break,
                    PageState::ReservedFree => activation += self.page_size,
                    PageState::CommittedFree => {}
                }
                index += 1;
            }
            if index == end {
                return Some((start..end, activation));
            }
            // No candidate crossing this particular page can succeed.
            start = index + 1;
        }
        None
    }

    fn backend_error(operation: VmOperation) -> SourceError {
        SourceError::Backend {
            domain: VM_BACKEND_DOMAIN,
            code: operation.source_error_code(),
        }
    }

    fn activate(&mut self, range: Range<usize>, charge: usize) -> Result<usize, ActivationError> {
        let mut pending = self
            .budget
            .try_hold(BudgetCharge::vm(0, charge, 0))
            .map_err(ActivationError::denied)?;
        let mut done = 0;
        pending.mark_started();
        for page in range {
            if self.metadata[page] != PageState::ReservedFree {
                continue;
            }
            let Some(address) = self.mapping.address(page * self.page_size) else {
                pending.commit(BudgetCharge::vm(0, done, 0));
                return Err(ActivationError::backend(done, 0));
            };
            match self.backend.commit(address, self.page_size) {
                PageResult::Complete => {
                    self.metadata[page] = PageState::CommittedFree;
                    done += self.page_size;
                }
                PageResult::Failed { uncertain } => {
                    let isolated = if uncertain {
                        self.metadata[page] = PageState::Quarantined;
                        self.page_size
                    } else {
                        0
                    };
                    pending.settle(
                        BudgetCharge::vm(0, done, 0),
                        BudgetCharge::vm(0, isolated, 0),
                    );
                    return Err(ActivationError::backend(done, isolated));
                }
            }
        }
        pending.commit(BudgetCharge::vm(0, done, 0));
        Ok(done)
    }

    /// Acquires one rounded lease and preserves preflight or partial activation
    /// details on failure. No partial lease is ever returned.
    pub fn try_acquire_detailed(
        &mut self,
        request: AllocRequest,
    ) -> Result<Extent, ActivationError> {
        let len = self.max_extent_len(request).map_err(ActivationError::new)?;
        let alignment = request.layout().align();
        let (range, charge) = self
            .find_run(len / self.page_size, alignment)
            .ok_or_else(|| ActivationError::new(SourceError::Exhausted))?;
        let base = self
            .mapping
            .address(range.start * self.page_size)
            .ok_or_else(|| ActivationError::new(SourceError::Exhausted))?;
        let done = self.activate(range.clone(), charge)?;
        // SAFETY: All rounded pages in the aligned run are now confirmed
        // writable. The source prevents re-leasing or unmapping live pages.
        let extent = unsafe { Extent::from_raw_parts(base, len, alignment) }
            .map_err(|_| ActivationError::backend(done, 0))?;
        self.metadata[range].fill(PageState::Leased);
        self.active_leases += 1;
        Ok(extent)
    }
}

impl<'metadata, P: BudgetPort<Vm>> VmCloseError<'metadata, P> {
    /// Returns the fixed close error.
    pub const fn error(&self) -> VmError {
        self.error
    }

    /// Returns the source after a failed close.
    pub fn into_source(self) -> VmSource<'metadata, P> {
        self.source
    }
}

impl<P: BudgetPort<Vm>> Display for VmCloseError<'_, P> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.error, formatter)
    }
}

impl<P: BudgetPort<Vm>> Error for VmCloseError<'_, P> {}

impl<P: BudgetPort<Vm>> fmt::Debug for VmCloseError<'_, P> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VmCloseError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl<P: BudgetPort<Vm>> Drop for VmSource<'_, P> {
    fn drop(&mut self) {
        if self.active_leases == 0 {
            self.unmap();
        }
        // SAFETY: The exclusively borrowed table is no longer bound to the
        // VM. A leaked mapping still owes its separate V and C balances.
        unsafe {
            self.budget
                .release(BudgetCharge::metadata(size_of_val(self.metadata)))
        };
    }
}

// SAFETY: Every successful lease is exactly the page-rounded request; any
// over-alignment gap remains outside the lease and consumes no R ticket.
unsafe impl<P: BudgetPort<Vm>> BoundedExtentSource for VmSource<'_, P> {
    fn max_extent_len(&self, request: AllocRequest) -> Result<usize, SourceError> {
        if self.mapping.exact().is_none() {
            return Err(Self::backend_error(VmOperation::Release));
        }
        if self.placement == Placement::Poisoned {
            return Err(Self::backend_error(VmOperation::SetPlacement));
        }
        Self::rounded(request.layout().size(), self.page_size).ok_or(SourceError::Unsupported)
    }
}

// SAFETY: Acquired extents contain only pages committed before lease publication. Each page is
// leased by at most one extent, and release returns those pages to the committed-free state.
unsafe impl<P: BudgetPort<Vm>> ExtentSource for VmSource<'_, P> {
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError> {
        self.try_acquire_detailed(request)
            .map_err(ActivationError::error)
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        let Some(base) = self.mapping.base else {
            return;
        };
        let Some(offset) = extent
            .base()
            .as_ptr()
            .addr()
            .checked_sub(base.as_ptr().addr())
        else {
            return;
        };
        if !offset.is_multiple_of(self.page_size) || !extent.len().is_multiple_of(self.page_size) {
            return;
        }
        let start = offset / self.page_size;
        let pages = extent.len() / self.page_size;
        let Some(end) = start.checked_add(pages) else {
            return;
        };
        if end > self.page_states().len()
            || !self.metadata[start..end]
                .iter()
                .all(|state| *state == PageState::Leased)
        {
            return;
        }
        let Some(active_leases) = self.active_leases.checked_sub(1) else {
            return;
        };
        self.metadata[start..end].fill(PageState::CommittedFree);
        self.active_leases = active_leases;
    }
}

// SAFETY: The backend only reclaims CommittedFree pages, never active leases.
unsafe impl<P: BudgetPort<Vm>> ReclaimFree for VmSource<'_, P> {
    type Report = ReclaimReport;
    type Error = ReclaimError;

    fn try_reclaim_free(&mut self, target: usize) -> Result<Self::Report, Self::Error> {
        self.try_decommit_free(target)
    }
}

impl<P: BudgetPort<Vm>> Inspect for VmSource<'_, P> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let bounds = self.commit_bounds();
        let node = output.push_node(
            "allocx-vm::VmSource",
            None,
            parent,
            MemoryStats::from_parts(MemoryStatsParts {
                source_reserved_bytes: self.confirmed_reserved_bytes(),
                source_committed_bytes: bounds.exact(),
                ..MemoryStatsParts::default()
            }),
        );
        let Some(node) = node else {
            return;
        };
        let leased = self.leased_pages();
        let reserved = if self.mapping.base.is_some() {
            (self.mapping.len - bounds.committed_upper_bytes()) / self.page_size
        } else {
            0
        };
        let free = bounds.known_active_bytes() / self.page_size - leased;
        for (name, value) in [
            ("allocx-vm::page_size", self.page_size),
            ("allocx-vm::reserved_free_pages", reserved),
            ("allocx-vm::committed_free_pages", free),
            ("allocx-vm::leased_pages", leased),
            ("allocx-vm::known_active_bytes", bounds.known_active_bytes()),
            ("allocx-vm::quarantined_bytes", bounds.quarantined_bytes()),
            (
                "allocx-vm::committed_upper_bytes",
                bounds.committed_upper_bytes(),
            ),
            ("allocx-vm::reservation_upper_bytes", self.reserved_bytes()),
            ("allocx-vm::page_table_bytes", size_of_val(self.metadata)),
        ] {
            let _ = output.push_counter(node, name, value, false);
        }
    }
}

#[cfg(test)]
struct FaultBackend {
    fail_commit_at: AtomicUsize,
    commit_calls: AtomicUsize,
    fail_decommit_at: AtomicUsize,
    decommit_calls: AtomicUsize,
    fail_release: AtomicBool,
}

#[cfg(test)]
impl FaultBackend {
    const fn new() -> Self {
        Self {
            fail_commit_at: AtomicUsize::new(usize::MAX),
            commit_calls: AtomicUsize::new(0),
            fail_decommit_at: AtomicUsize::new(usize::MAX),
            decommit_calls: AtomicUsize::new(0),
            fail_release: AtomicBool::new(false),
        }
    }
}

#[cfg(test)]
// SAFETY: Only an injected failure that skips the native call claims no change.
unsafe impl VmBackend for FaultBackend {
    fn page_size(&self) -> Option<usize> {
        NativeBackend::instance().page_size()
    }

    fn reserve(&self, length: usize) -> ReserveResult {
        NativeBackend::instance().reserve(length)
    }

    fn commit(&self, address: NonNull<u8>, length: usize) -> PageResult {
        let call = self.commit_calls.fetch_add(1, Ordering::Relaxed);
        if call == self.fail_commit_at.load(Ordering::Relaxed) {
            return PageResult::Failed { uncertain: false };
        }
        NativeBackend::instance().commit(address, length)
    }

    fn decommit(&self, address: NonNull<u8>, length: usize) -> PageResult {
        let call = self.decommit_calls.fetch_add(1, Ordering::Relaxed);
        if call == self.fail_decommit_at.load(Ordering::Relaxed) {
            return PageResult::Failed { uncertain: false };
        }
        NativeBackend::instance().decommit(address, length)
    }

    fn release(&self, address: NonNull<u8>, length: usize) -> ReleaseResult {
        if self.fail_release.swap(false, Ordering::Relaxed) {
            return ReleaseResult::Failed { uncertain: false };
        }
        NativeBackend::instance().release(address, length)
    }

    fn supports_placement(&self, kind: VmPlacementKind) -> bool {
        NativeBackend::instance().supports_placement(kind)
    }

    fn configure_placement(
        &self,
        address: NonNull<u8>,
        length: usize,
        placement: VmPlacement<'_>,
    ) -> Result<(), VmPlacementError> {
        NativeBackend::instance().configure_placement(address, length, placement)
    }

    fn query_placement(
        &self,
        address: NonNull<u8>,
        page_size: usize,
    ) -> Result<usize, VmPlacementQueryError> {
        NativeBackend::instance().query_placement(address, page_size)
    }
}

#[cfg(test)]
static FAULT_BACKEND: FaultBackend = FaultBackend::new();

#[cfg(test)]
fn test_source<'metadata>(metadata: &'metadata mut [PageState]) -> VmSource<'metadata> {
    match VmSource::try_new(8 * 1024 * 1024, metadata) {
        Ok(source) => source,
        Err(error) => panic!("test VM source construction failed: {}", error.error()),
    }
}

#[cfg(test)]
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
    assert_eq!(error.into_metadata()[0], PageState::Leased);
}

#[cfg(test)]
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
    assert_eq!(error.error(), VmError::ActiveLeases(1));
    let mut source = error.into_source();
    unsafe { source.release_extent(extent) };
    assert_eq!(unsafe { extent_base.as_ptr().read() }, 0x5a);

    let report = source
        .try_decommit_free(page_size * 2)
        .unwrap_or_else(|error| panic!("free-page decommit failed: {error}"));
    assert_eq!(report.bytes_decommitted(), page_size * 2);
    assert_eq!(report.committed_bytes_remaining(), Some(0));
    assert!(
        source
            .page_states()
            .iter()
            .all(|state| *state == PageState::ReservedFree)
    );
    let restored = match source.try_acquire(request_for_inspect(page_size * 2)) {
        Ok(extent) => extent,
        Err(error) => panic!("extent reacquisition after decommit failed: {error}"),
    };
    assert_eq!(unsafe { restored.base().as_ptr().read() }, 0);
    unsafe { source.release_extent(restored) };
    assert!(source.try_close().is_ok());
}

#[cfg(test)]
#[test]
fn backend_failures_keep_partial_commit_and_reclaim_progress() {
    let mut metadata = [PageState::ReservedFree; 4096];
    FAULT_BACKEND.commit_calls.store(0, Ordering::Relaxed);
    FAULT_BACKEND.fail_commit_at.store(1, Ordering::Relaxed);
    let mut source = match VmSource::try_new_with_backend(
        8 * 1024 * 1024,
        &mut metadata,
        &FAULT_BACKEND,
        Unmetered,
    ) {
        Ok(source) => source,
        Err(error) => panic!("test VM source construction failed: {}", error.error()),
    };
    let page_size = source.page_size();
    let request = AllocRequest::try_new(
        Layout::from_size_align(page_size * 3, 1)
            .unwrap_or_else(|_| panic!("test layout must be valid")),
    )
    .unwrap_or_else(|_| panic!("test request must be valid"));
    assert!(matches!(
        source.try_acquire(request),
        Err(SourceError::Backend { code: 2, .. })
    ));
    assert_eq!(source.page_states()[0], PageState::CommittedFree);
    assert_eq!(source.page_states()[1], PageState::ReservedFree);
    assert_eq!(source.leased_pages(), 0);

    FAULT_BACKEND
        .fail_commit_at
        .store(usize::MAX, Ordering::Relaxed);
    FAULT_BACKEND.commit_calls.store(0, Ordering::Relaxed);
    let extent = match source.try_acquire(request) {
        Ok(extent) => extent,
        Err(error) => panic!("retry after partial commit failed: {error}"),
    };
    unsafe { source.release_extent(extent) };

    FAULT_BACKEND.decommit_calls.store(0, Ordering::Relaxed);
    FAULT_BACKEND.fail_decommit_at.store(1, Ordering::Relaxed);
    let error = match source.try_decommit_free(page_size * 3) {
        Ok(_) => panic!("injected decommit failure was not observed"),
        Err(error) => error,
    };
    assert_eq!(error.error(), VmError::Backend(VmOperation::Decommit));
    assert_eq!(error.completed().bytes_decommitted(), page_size);
    assert_eq!(
        error.completed().committed_bytes_remaining(),
        Some(page_size * 2)
    );
    assert_eq!(source.page_states()[0], PageState::ReservedFree);
    assert_eq!(source.page_states()[1], PageState::CommittedFree);

    FAULT_BACKEND.fail_release.store(true, Ordering::Relaxed);
    let error = match source.try_close() {
        Ok(()) => panic!("injected release failure was not observed"),
        Err(error) => error,
    };
    assert_eq!(error.error(), VmError::Backend(VmOperation::Release));
    assert!(error.into_source().try_close().is_ok());
}

#[cfg(test)]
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
    let mut counters = [None; 9];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers were rejected"));
    source.inspect(&mut output, None);
    assert_eq!(output.report().counters_written(), 9);
    assert_eq!(
        output.nodes()[0].as_ref().map(|node| node.component()),
        Some("allocx-vm::VmSource")
    );
    unsafe { source.release_extent(extent) };
}

#[cfg(test)]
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

#[cfg(test)]
fn request_for_inspect(size: usize) -> AllocRequest {
    AllocRequest::try_new(
        Layout::from_size_align(size, 1).unwrap_or_else(|_| panic!("test layout must be valid")),
    )
    .unwrap_or_else(|_| panic!("test request must be valid"))
}
