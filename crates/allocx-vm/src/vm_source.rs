use core::{
    error::Error,
    fmt::{self, Display, Formatter},
    ptr::NonNull,
};

use crate::backend::{NativeBackend, VmBackend};
use allocx_core::{
    AllocRequest, BackendDomain, Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
    MemoryStatsParts,
};
use allocx_source::{Extent, ExtentSource, ReclaimFree, SourceError};

#[cfg(test)]
use core::{
    alloc::Layout,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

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
            Self::Backend => formatter.write_str("VM placement backend rejected the policy"),
        }
    }
}

impl Error for VmPlacementError {}

impl VmPlacementError {
    /// Returns the stable VM backend operation code for Core error mapping.
    pub const fn source_error_code(self) -> i32 {
        5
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
            Self::Backend(operation) => write!(formatter, "VM backend {operation} failed"),
            Self::ActiveLeases(count) => {
                write!(formatter, "VM reservation has {count} live leases")
            }
        }
    }
}

impl Error for VmError {}

/// A construction failure that returns the caller's page metadata unchanged.
#[derive(Debug)]
pub struct VmInitError<'metadata> {
    metadata: &'metadata mut [PageState],
    error: VmError,
}

impl<'metadata> VmInitError<'metadata> {
    /// Returns the fixed construction error.
    pub const fn error(&self) -> VmError {
        self.error
    }

    /// Returns the metadata owner for another construction attempt.
    pub fn into_metadata(self) -> &'metadata mut [PageState] {
        self.metadata
    }
}

impl Display for VmInitError<'_> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.error, formatter)
    }
}

impl Error for VmInitError<'_> {}

/// The result of one explicit free-page decommit pass.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReclaimReport {
    bytes_decommitted: usize,
    committed_bytes_remaining: usize,
}

impl ReclaimReport {
    /// Returns bytes accepted by the backend for decommit or discard.
    pub const fn bytes_decommitted(self) -> usize {
        self.bytes_decommitted
    }

    /// Returns source-committed bytes after this pass, including pages in live leases.
    pub const fn committed_bytes_remaining(self) -> usize {
        self.committed_bytes_remaining
    }
}

/// A decommit failure together with completed work and the remaining committed byte count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReclaimError {
    completed: ReclaimReport,
    error: VmError,
}

impl ReclaimError {
    /// Returns progress completed before the backend failure.
    pub const fn completed(self) -> ReclaimReport {
        self.completed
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
            "{} after decommitting {} bytes",
            self.error, self.completed.bytes_decommitted
        )
    }
}

impl Error for ReclaimError {}

#[derive(Clone, Copy)]
struct Reservation {
    base: NonNull<u8>,
    len: usize,
}

/// A virtual address reservation whose page-state table is supplied by its caller.
pub struct VmSource<'metadata> {
    reservation: Option<Reservation>,
    page_size: usize,
    page_count: usize,
    metadata: &'metadata mut [PageState],
    active_leases: usize,
    backend: &'static dyn VmBackend,
    placement_configured: bool,
    placement_poisoned: bool,
}

/// An explicit close failure that retains the source owner for retry.
pub struct VmCloseError<'metadata> {
    source: VmSource<'metadata>,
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
        Self::try_new_with_backend(reservation_bytes, metadata, NativeBackend::instance())
    }

    fn try_new_with_backend(
        reservation_bytes: usize,
        metadata: &'metadata mut [PageState],
        backend: &'static dyn VmBackend,
    ) -> Result<Self, VmInitError<'metadata>> {
        let Some(page_size) = backend.page_size() else {
            return Err(VmInitError {
                metadata,
                error: VmError::InvalidPageSize,
            });
        };
        if !page_size.is_power_of_two() {
            return Err(VmInitError {
                metadata,
                error: VmError::InvalidPageSize,
            });
        }
        let Some(reservation_len) = Self::round_up(reservation_bytes, page_size) else {
            return Err(VmInitError {
                metadata,
                error: VmError::InvalidReservationSize,
            });
        };
        if reservation_bytes == 0 || reservation_len > isize::MAX as usize {
            return Err(VmInitError {
                metadata,
                error: VmError::InvalidReservationSize,
            });
        }
        let page_count = reservation_len / page_size;
        if metadata.len() < page_count {
            let available_pages = metadata.len();
            return Err(VmInitError {
                metadata,
                error: VmError::MetadataTooSmall {
                    required_pages: page_count,
                    available_pages,
                },
            });
        }
        let Some(base) = backend.reserve(reservation_len) else {
            return Err(VmInitError {
                metadata,
                error: VmError::Backend(VmOperation::Reserve),
            });
        };
        if (base.as_ptr() as usize)
            .checked_add(reservation_len)
            .is_none()
            || base.as_ptr().align_offset(page_size) != 0
        {
            let _ = backend.release(base, reservation_len);
            return Err(VmInitError {
                metadata,
                error: VmError::InvalidReservationSize,
            });
        }
        metadata[..page_count].fill(PageState::ReservedFree);
        Ok(Self {
            reservation: Some(Reservation {
                base,
                len: reservation_len,
            }),
            page_size,
            page_count,
            metadata,
            active_leases: 0,
            backend,
            placement_configured: false,
            placement_poisoned: false,
        })
    }

    /// Returns the operating system page size.
    pub const fn page_size(&self) -> usize {
        self.page_size
    }

    /// Reports whether this target backend implements the exact policy semantics.
    pub fn supports_placement(kind: VmPlacementKind) -> bool {
        NativeBackend::instance().supports_placement(kind)
    }

    /// Installs policy while all pages are inactive and before their next activation or fault.
    pub fn try_configure_placement(
        &mut self,
        placement: VmPlacement<'_>,
    ) -> Result<(), VmPlacementError> {
        if self.placement_configured
            || self.active_leases != 0
            || self.metadata[..self.page_count]
                .iter()
                .any(|state| *state != PageState::ReservedFree)
        {
            return Err(VmPlacementError::SourceAlreadyUsed);
        }
        if self.placement_poisoned && placement.kind() != VmPlacementKind::Default {
            return Err(VmPlacementError::Backend);
        }
        if !self.backend.supports_placement(placement.kind()) {
            return Err(VmPlacementError::Unsupported);
        }
        if placement.kind() == VmPlacementKind::Default && !self.placement_poisoned {
            self.placement_configured = true;
            return Ok(());
        }
        let Some(reservation) = self.reservation else {
            return Err(VmPlacementError::SourceAlreadyUsed);
        };
        match self
            .backend
            .configure_placement(reservation.base, reservation.len, placement)
        {
            Ok(()) => {
                self.placement_configured = true;
                self.placement_poisoned = false;
                Ok(())
            }
            Err(error) => {
                self.placement_poisoned = true;
                Err(error)
            }
        }
    }

    /// Replaces a reservation after a failed policy call so fallback starts from a clean mapping.
    pub fn try_reset_placement(&mut self) -> Result<(), VmPlacementError> {
        if !self.placement_poisoned
            || self.placement_configured
            || self.active_leases != 0
            || self.metadata[..self.page_count]
                .iter()
                .any(|state| *state != PageState::ReservedFree)
        {
            return Err(VmPlacementError::SourceAlreadyUsed);
        }
        let Some(reservation) = self.reservation else {
            return Err(VmPlacementError::Backend);
        };
        if !self.backend.release(reservation.base, reservation.len) {
            return Err(VmPlacementError::Backend);
        }
        self.reservation = None;
        let Some(base) = self.backend.reserve(reservation.len) else {
            return Err(VmPlacementError::Backend);
        };
        self.reservation = Some(Reservation {
            base,
            len: reservation.len,
        });
        if (base.as_ptr() as usize)
            .checked_add(reservation.len)
            .is_none()
            || !(base.as_ptr() as usize).is_multiple_of(self.page_size)
        {
            return Err(VmPlacementError::Backend);
        }
        self.metadata[..self.page_count].fill(PageState::ReservedFree);
        self.placement_configured = true;
        self.placement_poisoned = false;
        Ok(())
    }

    /// Queries the current NUMA node for the page containing `address`, when supported.
    pub fn query_placement(&self, address: NonNull<u8>) -> Result<usize, VmPlacementQueryError> {
        self.backend.query_placement(address, self.page_size)
    }

    /// Returns the page-rounded reservation length.
    pub fn reserved_bytes(&self) -> usize {
        self.reservation.map_or(0, |reservation| reservation.len)
    }

    /// Returns immutable state for every page in the reservation.
    pub fn page_states(&self) -> &[PageState] {
        &self.metadata[..self.page_count]
    }

    /// Returns source-committed bytes, including currently leased pages.
    pub fn committed_bytes(&self) -> usize {
        self.metadata[..self.page_count]
            .iter()
            .filter(|state| matches!(state, PageState::CommittedFree | PageState::Leased))
            .count()
            * self.page_size
    }

    /// Returns the number of pages held by live extent leases.
    pub fn leased_pages(&self) -> usize {
        self.metadata[..self.page_count]
            .iter()
            .filter(|state| **state == PageState::Leased)
            .count()
    }

    /// Decommits free committed pages until target bytes are met or no free pages remain.
    ///
    /// Page granularity may make completed progress exceed the target. If a backend operation
    /// fails, the error preserves prior progress and the exact remaining committed count.
    pub fn try_decommit_free(
        &mut self,
        target_bytes: usize,
    ) -> Result<ReclaimReport, ReclaimError> {
        let mut bytes_decommitted = 0usize;
        if target_bytes != 0 {
            for page_index in 0..self.page_count {
                if self.metadata[page_index] != PageState::CommittedFree {
                    continue;
                }
                let Some(address) = self.page_address(page_index) else {
                    return Err(self.reclaim_error(bytes_decommitted, VmOperation::Decommit));
                };
                if !self.backend.decommit(address, self.page_size) {
                    return Err(self.reclaim_error(bytes_decommitted, VmOperation::Decommit));
                }
                self.metadata[page_index] = PageState::ReservedFree;
                bytes_decommitted += self.page_size;
                if bytes_decommitted >= target_bytes {
                    break;
                }
            }
        }
        Ok(ReclaimReport {
            bytes_decommitted,
            committed_bytes_remaining: self.committed_bytes(),
        })
    }

    /// Releases the reservation if no extent lease is live.
    ///
    /// On failure, the error owns the usable source so the caller can retry or inspect it.
    pub fn try_close(mut self) -> Result<(), VmCloseError<'metadata>> {
        let lease_count = self.active_leases;
        if lease_count != 0 {
            return Err(VmCloseError {
                source: self,
                error: VmError::ActiveLeases(lease_count),
            });
        }
        let Some(reservation) = self.reservation else {
            return Err(VmCloseError {
                source: self,
                error: VmError::Backend(VmOperation::Release),
            });
        };
        if !self.backend.release(reservation.base, reservation.len) {
            return Err(VmCloseError {
                source: self,
                error: VmError::Backend(VmOperation::Release),
            });
        }
        self.reservation = None;
        self.metadata[..self.page_count].fill(PageState::ReservedFree);
        Ok(())
    }

    fn round_up(value: usize, multiple: usize) -> Option<usize> {
        value
            .checked_add(multiple.checked_sub(1)?)?
            .checked_div(multiple)?
            .checked_mul(multiple)
    }

    fn find_run(&self, requested_pages: usize, alignment: usize) -> Option<usize> {
        let max_start = self.page_count.checked_sub(requested_pages)?;
        let reservation = self.reservation?;
        let base_address = reservation.base.as_ptr() as usize;
        for start in 0..=max_start {
            let offset = start.checked_mul(self.page_size)?;
            let address = base_address.checked_add(offset)?;
            if address % alignment != 0 {
                continue;
            }
            let end = start.checked_add(requested_pages)?;
            if self.metadata[start..end]
                .iter()
                .all(|state| *state != PageState::Leased)
            {
                return Some(start);
            }
        }
        None
    }

    fn page_address(&self, page_index: usize) -> Option<NonNull<u8>> {
        let reservation = self.reservation?;
        let offset = page_index.checked_mul(self.page_size)?;
        if offset >= reservation.len {
            return None;
        }
        // SAFETY: The checked offset is a page start strictly inside this active reservation.
        NonNull::new(unsafe { reservation.base.as_ptr().add(offset) })
    }

    fn reclaim_error(&self, bytes_decommitted: usize, operation: VmOperation) -> ReclaimError {
        ReclaimError {
            completed: ReclaimReport {
                bytes_decommitted,
                committed_bytes_remaining: self.committed_bytes(),
            },
            error: VmError::Backend(operation),
        }
    }

    fn source_backend_error(operation_code: i32) -> SourceError {
        SourceError::Backend {
            domain: VM_BACKEND_DOMAIN,
            code: operation_code,
        }
    }

    fn placement_source_error() -> SourceError {
        Self::source_backend_error(VmPlacementError::Backend.source_error_code())
    }
}

impl<'metadata> VmCloseError<'metadata> {
    /// Returns the fixed close error.
    pub const fn error(&self) -> VmError {
        self.error
    }

    /// Returns the source after a failed close.
    pub fn into_source(self) -> VmSource<'metadata> {
        self.source
    }
}

impl Display for VmCloseError<'_> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.error, formatter)
    }
}

impl Error for VmCloseError<'_> {}

impl fmt::Debug for VmCloseError<'_> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VmCloseError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl Drop for VmSource<'_> {
    fn drop(&mut self) {
        if self.active_leases != 0 {
            return;
        }
        if let Some(reservation) = self.reservation
            && self.backend.release(reservation.base, reservation.len)
        {
            self.reservation = None;
            self.metadata[..self.page_count].fill(PageState::ReservedFree);
        }
    }
}

// SAFETY: Acquired extents contain only pages committed before lease publication. Each page is
// leased by at most one extent, and release returns those pages to the committed-free state.
unsafe impl ExtentSource for VmSource<'_> {
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError> {
        if self.placement_poisoned {
            return Err(Self::placement_source_error());
        }
        let Some(rounded_len) = Self::round_up(request.layout().size(), self.page_size) else {
            return Err(SourceError::Unsupported);
        };
        if rounded_len > isize::MAX as usize {
            return Err(SourceError::Unsupported);
        }
        let requested_pages = rounded_len / self.page_size;
        let Some(start) = self.find_run(requested_pages, request.layout().align()) else {
            return Err(SourceError::Exhausted);
        };
        let Some(end) = start.checked_add(requested_pages) else {
            return Err(SourceError::Exhausted);
        };
        for page_index in start..end {
            if self.metadata[page_index] == PageState::ReservedFree {
                let Some(address) = self.page_address(page_index) else {
                    return Err(SourceError::Exhausted);
                };
                if !self.backend.commit(address, self.page_size) {
                    return Err(Self::source_backend_error(
                        VmOperation::Commit.source_error_code(),
                    ));
                }
                self.metadata[page_index] = PageState::CommittedFree;
            }
        }
        let Some(base) = self.page_address(start) else {
            return Err(SourceError::Exhausted);
        };
        // SAFETY: The page-aligned base satisfies request alignment, all rounded pages are
        // committed, and the extent remains within this source's active reservation.
        let extent = unsafe { Extent::from_raw_parts(base, rounded_len, request.layout().align()) }
            .map_err(|_| SourceError::Unsupported)?;
        self.metadata[start..end].fill(PageState::Leased);
        self.active_leases += 1;
        Ok(extent)
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        let Some(reservation) = self.reservation else {
            return;
        };
        let Some(offset) =
            (extent.base().as_ptr() as usize).checked_sub(reservation.base.as_ptr() as usize)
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
        if end > self.page_count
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
unsafe impl ReclaimFree for VmSource<'_> {
    type Report = ReclaimReport;
    type Error = ReclaimError;

    fn try_reclaim_free(&mut self, target: usize) -> Result<Self::Report, Self::Error> {
        self.try_decommit_free(target)
    }
}

impl Inspect for VmSource<'_> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let node = output.push_node(
            "allocx-vm::VmSource",
            None,
            parent,
            MemoryStats::from_parts(MemoryStatsParts {
                source_reserved_bytes: Some(self.reserved_bytes()),
                source_committed_bytes: Some(self.committed_bytes()),
                ..MemoryStatsParts::default()
            }),
        );
        let Some(node) = node else {
            return;
        };
        let mut reserved_free_pages = 0usize;
        let mut committed_free_pages = 0usize;
        let mut leased_pages = 0usize;
        for state in self.page_states() {
            match state {
                PageState::ReservedFree => reserved_free_pages += 1,
                PageState::CommittedFree => committed_free_pages += 1,
                PageState::Leased => leased_pages += 1,
            }
        }
        let _ = output.push_counter(node, "allocx-vm::page_size", self.page_size, false);
        let _ = output.push_counter(
            node,
            "allocx-vm::reserved_free_pages",
            reserved_free_pages,
            false,
        );
        let _ = output.push_counter(
            node,
            "allocx-vm::committed_free_pages",
            committed_free_pages,
            false,
        );
        let _ = output.push_counter(node, "allocx-vm::leased_pages", leased_pages, false);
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
impl VmBackend for FaultBackend {
    fn page_size(&self) -> Option<usize> {
        NativeBackend::instance().page_size()
    }

    fn reserve(&self, length: usize) -> Option<NonNull<u8>> {
        NativeBackend::instance().reserve(length)
    }

    fn commit(&self, address: NonNull<u8>, length: usize) -> bool {
        let call = self.commit_calls.fetch_add(1, Ordering::Relaxed);
        if call == self.fail_commit_at.load(Ordering::Relaxed) {
            return false;
        }
        NativeBackend::instance().commit(address, length)
    }

    fn decommit(&self, address: NonNull<u8>, length: usize) -> bool {
        let call = self.decommit_calls.fetch_add(1, Ordering::Relaxed);
        if call == self.fail_decommit_at.load(Ordering::Relaxed) {
            return false;
        }
        NativeBackend::instance().decommit(address, length)
    }

    fn release(&self, address: NonNull<u8>, length: usize) -> bool {
        if self.fail_release.swap(false, Ordering::Relaxed) {
            return false;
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
    assert_eq!(report.committed_bytes_remaining(), page_size * 2);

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
    assert_eq!(report.committed_bytes_remaining(), 0);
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
    let mut source =
        match VmSource::try_new_with_backend(8 * 1024 * 1024, &mut metadata, &FAULT_BACKEND) {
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
    assert_eq!(error.completed().committed_bytes_remaining(), page_size * 2);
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
