use core::{
    error::Error,
    fmt::{self, Display, Formatter},
    ptr::NonNull,
};

use allocx_core::{BudgetCharge, BudgetPort, Unmetered, Vm};

use crate::hosted::{
    backend::{ReleaseResult, ReserveFailure, VmBackend},
    pages::VmMetadata,
    protocol::{
        VmError, VmOperation, VmPlacement, VmPlacementError, VmPlacementKind, VmPlacementQueryError,
    },
};

/// Lifecycle of the mapping. No address survives an uncertain release.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MappingState {
    /// Valid mapping, no fixed placement.
    Ready,
    /// Valid mapping with an accepted or explicitly reset policy.
    Configured,
    /// Rejected placement. Rebuild before acquiring.
    Poisoned,
    /// Release succeeded but a new mapping was not obtained.
    VacantAfterReset,
    /// Ownership is uncertain. No further operations on the old address are legal.
    OwnershipLost,
    /// Confirmed release with no leases.
    Closed,
}

/// Separating the mapping owner lets a successful close return the complete metadata input.
pub(super) struct Reservation<'m, P: BudgetPort<Vm> = Unmetered> {
    backend: &'m dyn VmBackend,
    base: Option<NonNull<u8>>,
    len: usize,
    leases: usize,
    state: MappingState,
    budget: Option<P>,
    metadata: usize,
    held_c: usize,
    unknown_c: usize,
}

/// Construction failure returning untouched metadata, including any unused suffix.
pub struct VmInitError<'m, P: BudgetPort<Vm> = Unmetered> {
    metadata: Option<VmMetadata<'m>>,
    error: VmError,
    budget: Option<P>,
    cleanup: Option<(NonNull<u8>, &'m dyn VmBackend)>,
    reserved: usize,
}

impl<'m, P: BudgetPort<Vm>> VmInitError<'m, P> {
    pub(super) fn new(
        metadata: VmMetadata<'m>,
        error: VmError,
        mut owner: Reservation<'m, P>,
    ) -> Self {
        // A failed constructor never binds the metadata or activates any pages.
        // Move just the failed mapping responsibility and its original port.
        let reserved = if owner.state == MappingState::OwnershipLost {
            owner.len
        } else {
            owner.reserved()
        };
        let cleanup = owner.base.take().map(|base| (base, owner.backend));
        Self {
            metadata: Some(metadata),
            error,
            budget: owner.budget.take(),
            cleanup,
            reserved,
        }
    }

    /// The fixed-size failure.
    pub const fn error(&self) -> VmError {
        self.error
    }

    /// Conservative reservation debit when construction cleanup was unconfirmed.
    pub const fn cleanup_bytes(&self) -> usize {
        self.reserved
    }

    /// Try cleanup again only when the original address is still owned.
    pub fn try_cleanup(&mut self) -> Result<(), VmError> {
        let Some((base, backend)) = self.cleanup else {
            return if self.reserved == 0 {
                Ok(())
            } else {
                Err(VmError::OwnershipLost)
            };
        };
        let port = self.budget.as_ref().expect("owned port");
        let charge = BudgetCharge::vm(self.reserved, 0, 0);
        // SAFETY: This is the original mapping; no extent was published or leased.
        match unsafe { backend.release(base, self.reserved) } {
            ReleaseResult::Released => {
                self.cleanup = None;
                self.reserved = 0;
                // SAFETY: The backend confirmed whole release.
                unsafe {
                    port.release(charge);
                }
                Ok(())
            }
            ReleaseResult::Failed { still_owned: true } => {
                Err(VmError::Backend(VmOperation::Release))
            }
            ReleaseResult::Failed { still_owned: false } => {
                self.cleanup = None;
                // SAFETY: The V charge is still held; this is its one transition to uncertainty.
                unsafe {
                    port.quarantine(charge);
                }
                Err(VmError::OwnershipLost)
            }
        }
    }

    /// Recover the metadata. The failed owner attempts any legal cleanup on drop.
    pub fn into_metadata(mut self) -> VmMetadata<'m> {
        self.metadata.take().expect("owned metadata")
    }

    /// Recover the complete metadata and account port after the final cleanup attempt.
    /// Unreturned or unknown mapping debt remains in the account.
    pub fn into_parts(mut self) -> (VmMetadata<'m>, P) {
        let _ = self.try_cleanup();
        (
            self.metadata.take().expect("owned metadata"),
            self.budget.take().expect("owned port"),
        )
    }
}

impl<P: BudgetPort<Vm>> Drop for VmInitError<'_, P> {
    fn drop(&mut self) {
        if self.budget.is_some() {
            let _ = self.try_cleanup();
        }
    }
}

impl<P: BudgetPort<Vm>> Display for VmInitError<'_, P> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.error, f)
    }
}

impl<P: BudgetPort<Vm>> fmt::Debug for VmInitError<'_, P> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("VmInitError")
            .field("error", &self.error)
            .field("cleanup_bytes", &self.cleanup_bytes())
            .finish_non_exhaustive()
    }
}

impl<P: BudgetPort<Vm>> Error for VmInitError<'_, P> {}

impl<'m, P: BudgetPort<Vm>> Reservation<'m, P> {
    pub(super) fn empty(backend: &'m dyn VmBackend, len: usize, budget: P) -> Self {
        Self {
            backend,
            base: None,
            len,
            leases: 0,
            state: MappingState::VacantAfterReset,
            budget: Some(budget),
            metadata: 0,
            held_c: 0,
            unknown_c: 0,
        }
    }

    pub(super) fn budget(&self) -> &P {
        self.budget.as_ref().expect("owned port")
    }

    pub(super) fn reserve(
        &mut self,
        page_size: usize,
        metadata: usize,
    ) -> Result<NonNull<u8>, VmError> {
        let charge = BudgetCharge::vm(self.len, 0, metadata);
        let v = BudgetCharge::vm(self.len, 0, 0);
        let port = self.budget.as_ref().expect("owned port");
        let mut pending = port.try_hold(charge).map_err(VmError::Budget)?;
        pending.mark_started();
        let base = match self.backend.reserve(self.len) {
            Ok(ptr) => ptr,
            Err(ReserveFailure::OwnershipLost) => {
                self.state = MappingState::OwnershipLost;
                let _ = pending.settle_parts(BudgetCharge::zero(), v);
                return Err(VmError::OwnershipLost);
            }
            Err(ReserveFailure::Denied) => {
                let _ = pending.confirm_unused();
                return Err(VmError::Backend(VmOperation::Reserve));
            }
        };
        if !base.addr().get().is_multiple_of(page_size)
            || base.addr().get().checked_add(self.len).is_none()
        {
            // SAFETY: The reservation is newly acquired and was never published.
            return match unsafe { self.backend.release(base, self.len) } {
                ReleaseResult::Released => {
                    let _ = pending.confirm_unused();
                    Err(VmError::InvalidReservationSize)
                }
                ReleaseResult::Failed { still_owned: true } => {
                    let _ = pending.settle_parts(v, BudgetCharge::zero());
                    self.base = Some(base);
                    self.state = MappingState::Poisoned;
                    Err(VmError::Backend(VmOperation::Release))
                }
                ReleaseResult::Failed { still_owned: false } => {
                    let _ = pending.settle_parts(BudgetCharge::zero(), v);
                    self.state = MappingState::OwnershipLost;
                    Err(VmError::OwnershipLost)
                }
            };
        }
        let _ = pending.commit_all();
        self.base = Some(base);
        self.metadata += metadata;
        self.state = MappingState::Ready;
        Ok(base)
    }

    // The activation hold has been settled for the actual confirmed/unknown outcome.
    pub(super) fn activated(&mut self, confirmed: usize, unknown: usize) {
        self.held_c += confirmed;
        self.unknown_c += unknown;
    }

    pub(super) fn discarded(&mut self, confirmed: usize, unknown: usize) {
        // SAFETY: These are disjoint outcomes for previously confirmed pages.
        unsafe {
            if confirmed != 0 {
                self.budget().release(BudgetCharge::vm(0, confirmed, 0));
            }
            if unknown != 0 {
                self.budget().quarantine(BudgetCharge::vm(0, unknown, 0));
            }
        }
        self.held_c -= confirmed + unknown;
        self.unknown_c += unknown;
    }

    pub(super) fn repaired(&mut self, confirmed: usize) {
        // SAFETY: These bytes were previously isolated and are now confirmed active.
        if confirmed != 0 {
            unsafe {
                self.budget()
                    .resolve(BudgetCharge::vm(0, confirmed, 0), true);
            }
        }
        self.unknown_c -= confirmed;
        self.held_c += confirmed;
    }

    pub(super) fn state(&self) -> MappingState {
        self.state
    }

    pub(super) fn live(&self) -> bool {
        matches!(self.state, MappingState::Ready | MappingState::Configured)
    }

    pub(super) fn reserved(&self) -> usize {
        if self.base.is_some() { self.len } else { 0 }
    }

    pub(super) fn backend(&self) -> &'m dyn VmBackend {
        self.backend
    }

    pub(super) fn base(&self) -> Option<NonNull<u8>> {
        self.base
    }

    pub(super) fn leases(&self) -> usize {
        self.leases
    }

    pub(super) fn add_lease(&mut self) {
        self.leases += 1
    }

    pub(super) fn return_lease(&mut self) {
        self.leases -= 1
    }

    pub(super) fn configure(&mut self, placement: VmPlacement<'_>) -> Result<(), VmPlacementError> {
        if self.state != MappingState::Ready {
            return Err(if self.state == MappingState::Poisoned {
                VmPlacementError::Backend
            } else {
                VmPlacementError::SourceAlreadyUsed
            });
        }
        if !self.backend.supports_placement(placement.kind()) {
            return Err(VmPlacementError::Unsupported);
        }
        let base = self.base.ok_or(VmPlacementError::Backend)?;
        // SAFETY: the source verified all pages are inactive; Ready owns the original
        // base and length, and exclusive access prevents concurrent transitions.
        if placement.kind() != VmPlacementKind::Default
            && let Err(error) =
                unsafe { self.backend.configure_placement(base, self.len, placement) }
        {
            self.state = MappingState::Poisoned;
            return Err(error);
        }
        self.state = MappingState::Configured;
        Ok(())
    }

    pub(super) fn reset(&mut self, page_size: usize) -> Result<NonNull<u8>, VmPlacementError> {
        match self.state {
            MappingState::Poisoned => {
                self.close()
                    .map_err(|_| VmPlacementError::Reset(VmOperation::Release))?;
                self.state = MappingState::VacantAfterReset;
            }
            MappingState::VacantAfterReset => {}
            _ => return Err(VmPlacementError::SourceAlreadyUsed),
        }
        let base = self.reserve(page_size, 0).map_err(|e| match e {
            VmError::Budget(reason) => VmPlacementError::Budget(reason),
            VmError::OwnershipLost => VmPlacementError::Reset(VmOperation::Release),
            _ => VmPlacementError::Reset(VmOperation::Reserve),
        })?;
        self.state = MappingState::Configured;
        Ok(base)
    }

    pub(super) fn query(
        &self,
        address: NonNull<u8>,
        page_size: usize,
    ) -> Result<usize, VmPlacementQueryError> {
        let base = self.base.ok_or(VmPlacementQueryError::Unavailable)?;
        let offset = address.addr().get().wrapping_sub(base.addr().get());
        if !self.live() || offset >= self.len {
            return Err(VmPlacementQueryError::Unavailable);
        }
        self.backend.query_placement(address, page_size)
    }

    pub(super) fn close(&mut self) -> Result<(), VmError> {
        if self.leases != 0 {
            return Err(VmError::ActiveLeases(self.leases));
        }
        if self.state == MappingState::OwnershipLost {
            return Err(VmError::OwnershipLost);
        }
        if let Some(base) = self.base {
            // SAFETY: The original base is kept only when ownership is certain;
            // the zero-lease check above also applies to Drop and placement reset.
            match unsafe { self.backend.release(base, self.len) } {
                ReleaseResult::Released => {
                    self.base = None;
                    // SAFETY: Confirmed whole unmap extinguishes V and every C debit.
                    unsafe {
                        self.budget()
                            .release(BudgetCharge::vm(self.len, self.held_c, 0));
                        if self.unknown_c != 0 {
                            self.budget()
                                .resolve(BudgetCharge::vm(0, self.unknown_c, 0), false);
                        }
                    }
                    self.held_c = 0;
                    self.unknown_c = 0;
                }
                ReleaseResult::Failed { still_owned: true } => {
                    return Err(VmError::Backend(VmOperation::Release));
                }
                ReleaseResult::Failed { still_owned: false } => {
                    self.base = None;
                    self.state = MappingState::OwnershipLost;
                    // SAFETY: The old confirmed V and C are still charged once.
                    unsafe {
                        self.budget()
                            .quarantine(BudgetCharge::vm(self.len, self.held_c, 0));
                    }
                    self.unknown_c += self.held_c;
                    self.held_c = 0;
                    return Err(VmError::OwnershipLost);
                }
            }
        }
        self.state = MappingState::Closed;
        Ok(())
    }
}

impl<P: BudgetPort<Vm>> Drop for Reservation<'_, P> {
    fn drop(&mut self) {
        // A live lease suppresses unmap. An uncertain address is forgotten, never retried.
        if let Some(port) = self.budget.as_ref() {
            // SAFETY: No source will again access its bookkeeping metadata.
            if self.metadata != 0 {
                unsafe {
                    port.release(BudgetCharge::vm(0, 0, self.metadata));
                }
            }
            let _ = self.close();
        }
    }
}
