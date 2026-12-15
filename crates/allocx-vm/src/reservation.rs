use core::{
    error::Error,
    fmt::{self, Display, Formatter},
    ptr::NonNull,
};

use crate::{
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
pub(super) struct Reservation<'m> {
    backend: &'m dyn VmBackend,
    base: Option<NonNull<u8>>,
    len: usize,
    leases: usize,
    state: MappingState,
}

/// Construction failure returning untouched metadata, including any unused suffix.
pub struct VmInitError<'m> {
    metadata: VmMetadata<'m>,
    error: VmError,
    cleanup: Option<Reservation<'m>>,
}

impl<'m> VmInitError<'m> {
    pub(super) fn new(
        metadata: VmMetadata<'m>,
        error: VmError,
        cleanup: Option<Reservation<'m>>,
    ) -> Self {
        Self {
            metadata,
            error,
            cleanup,
        }
    }

    /// The fixed-size failure.
    pub const fn error(&self) -> VmError {
        self.error
    }

    /// Bytes conservatively retained if an invalid mapping could not be discarded.
    pub fn cleanup_bytes(&self) -> usize {
        self.cleanup.as_ref().map_or(0, |owner| owner.len)
    }

    /// Retry cleanup only if the backend proved the original mapping was retained.
    pub fn try_cleanup(&mut self) -> Result<(), VmError> {
        if let Some(owner) = self.cleanup.as_mut() {
            owner.close()?;
            self.cleanup = None;
        }
        Ok(())
    }

    /// Recover the entire input. Known-owned mappings get a final cleanup attempt on drop.
    pub fn into_metadata(self) -> VmMetadata<'m> {
        self.metadata
    }
}

impl Display for VmInitError<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.error, f)
    }
}

impl fmt::Debug for VmInitError<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("VmInitError")
            .field("error", &self.error)
            .field("cleanup_bytes", &self.cleanup_bytes())
            .finish_non_exhaustive()
    }
}

impl Error for VmInitError<'_> {}

impl<'m> Reservation<'m> {
    pub(super) fn empty(backend: &'m dyn VmBackend, len: usize) -> Self {
        Self {
            backend,
            base: None,
            len,
            leases: 0,
            state: MappingState::VacantAfterReset,
        }
    }

    pub(super) fn reserve(&mut self, page_size: usize) -> Result<NonNull<u8>, VmError> {
        let base = match self.backend.reserve(self.len) {
            Ok(ptr) => ptr,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Err(ReserveFailure::OwnershipLost) => {
                self.state = MappingState::OwnershipLost;
                return Err(VmError::OwnershipLost);
            }
            Err(ReserveFailure::Denied) => return Err(VmError::Backend(VmOperation::Reserve)),
        };
        self.base = Some(base);
        if !base.addr().get().is_multiple_of(page_size)
            || base.addr().get().checked_add(self.len).is_none()
        {
            self.state = MappingState::Poisoned;
            self.close()?;
            self.state = MappingState::VacantAfterReset;
            return Err(VmError::InvalidReservationSize);
        }
        self.state = MappingState::Ready;
        Ok(base)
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
        if placement.kind() != VmPlacementKind::Default
            && let Err(error) = self.backend.configure_placement(base, self.len, placement)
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
                self.close().map_err(|_| VmPlacementError::Backend)?;
                self.state = MappingState::VacantAfterReset;
            }
            MappingState::VacantAfterReset => {}
            _ => return Err(VmPlacementError::SourceAlreadyUsed),
        }
        let base = self
            .reserve(page_size)
            .map_err(|_| VmPlacementError::Backend)?;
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
                ReleaseResult::Released => self.base = None,
                ReleaseResult::Failed { still_owned: true } => {
                    return Err(VmError::Backend(VmOperation::Release));
                }
                ReleaseResult::Failed { still_owned: false } => {
                    self.base = None;
                    self.state = MappingState::OwnershipLost;
                    return Err(VmError::OwnershipLost);
                }
            }
        }
        self.state = MappingState::Closed;
        Ok(())
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        // A live lease suppresses unmap. An uncertain address is forgotten, never retried.
        let _ = self.close();
    }
}
