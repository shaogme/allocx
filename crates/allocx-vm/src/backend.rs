use core::{num::NonZeroUsize, ptr::NonNull};

use crate::hosted::protocol::{
    VmPlacement, VmPlacementError, VmPlacementKind, VmPlacementQueryError,
};
use allocx_sys::vm::{ByteSpan, Cause, RawReservation, ReserveFailure as SysReserveFailure};

#[cfg(target_os = "linux")]
use allocx_sys::numa::{InstallError, Placement};

/// A failure is evidence only for a confirmed prefix and an unknown band.
/// Any remaining suffix is *proven* unchanged by the backend.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BatchResult {
    Complete,
    Failed { confirmed: usize, uncertain: usize },
}

impl BatchResult {
    fn native(result: Result<(), Cause>, pages: usize) -> Self {
        if result.is_ok() {
            Self::Complete
        } else {
            Self::Failed {
                confirmed: 0,
                uncertain: pages,
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ReleaseResult {
    Released,
    Failed { still_owned: bool },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ReserveFailure {
    Denied,
    OwnershipLost,
}

/// Operations shared by native VM backends and deterministic failure test backends.
///
/// # Safety
/// A successful reservation must be an exclusive, stable region with the original
/// provenance for all page offsets. A commit receipt certifies writability of
/// exactly its confirmed pages. Page operations cannot change addresses or
/// neighboring pages. A failed attempt must not overstate the unchanged suffix
/// or continued ownership. Callbacks, unwind and reentry are forbidden.
pub(super) unsafe trait VmBackend: Sync {
    fn page_size(&self) -> Option<usize>;

    fn reserve(&self, length: usize) -> Result<NonNull<u8>, ReserveFailure>;

    /// # Safety
    /// This nonempty, page-aligned subset of one live reservation consists
    /// only of inactive or isolated pages. Length is pages times page size.
    unsafe fn commit(&self, address: NonNull<u8>, length: usize, pages: usize) -> BatchResult;

    /// # Safety
    /// All pages of the nonempty aligned span belong to this source, are
    /// committed-free, and have no live users. Length equals pages times page size.
    unsafe fn decommit(&self, address: NonNull<u8>, length: usize, pages: usize) -> BatchResult;

    /// # Safety
    /// Original reservation and length, still owned, with no outstanding leases.
    unsafe fn release(&self, address: NonNull<u8>, length: usize) -> ReleaseResult;

    fn supports_placement(&self, kind: VmPlacementKind) -> bool;

    /// # Safety
    /// Original live, page-aligned reservation in its entirety, still
    /// exclusively controlled and never leased or concurrently transitioned.
    unsafe fn configure_placement(
        &self,
        address: NonNull<u8>,
        length: usize,
        placement: VmPlacement<'_>,
    ) -> Result<(), VmPlacementError>;

    fn query_placement(
        &self,
        address: NonNull<u8>,
        page_size: usize,
    ) -> Result<usize, VmPlacementQueryError>;
}

pub(super) struct NativeBackend;

static NATIVE_BACKEND: NativeBackend = NativeBackend;

impl NativeBackend {
    pub(super) const fn instance() -> &'static dyn VmBackend {
        &NATIVE_BACKEND
    }
}

// SAFETY: The reservation owner retains the original base/length from the
// consumed sys ticket. OS failures without per-page evidence quarantine the
// entire batch; an uncertain release never returns authority to retry.
unsafe impl VmBackend for NativeBackend {
    fn page_size(&self) -> Option<usize> {
        RawReservation::page_size().ok().map(NonZeroUsize::get)
    }

    fn reserve(&self, length: usize) -> Result<NonNull<u8>, ReserveFailure> {
        let bytes = NonZeroUsize::new(length).ok_or(ReserveFailure::Denied)?;
        RawReservation::reserve(bytes)
            .map(|ticket| ticket.into_raw_parts().0)
            .map_err(|failure| match failure {
                SysReserveFailure::NoMapping(_) => ReserveFailure::Denied,
                SysReserveFailure::OwnershipUnknown(_) => ReserveFailure::OwnershipLost,
            })
    }

    unsafe fn commit(&self, address: NonNull<u8>, length: usize, pages: usize) -> BatchResult {
        let bytes = NonZeroUsize::new(length).expect("nonempty batch");
        // SAFETY: inherited from VmBackend::commit: bounded, aligned R/Q span, unleased.
        BatchResult::native(unsafe { ByteSpan::new(address, bytes).commit() }, pages)
    }

    unsafe fn decommit(&self, address: NonNull<u8>, length: usize, pages: usize) -> BatchResult {
        let bytes = NonZeroUsize::new(length).expect("nonempty batch");
        // SAFETY: inherited from VmBackend::decommit: bounded, aligned committed-free span.
        BatchResult::native(unsafe { ByteSpan::new(address, bytes).discard() }, pages)
    }

    unsafe fn release(&self, address: NonNull<u8>, length: usize) -> ReleaseResult {
        let bytes = NonZeroUsize::new(length).expect("nonempty reservation");
        // SAFETY: sole owner supplies original parts exactly once, without
        // active leases or a previous uncertain release. No duplicate ticket.
        match unsafe { RawReservation::from_raw_parts(address, bytes).release() } {
            Ok(()) => ReleaseResult::Released,
            Err(_) => ReleaseResult::Failed { still_owned: false },
        }
    }

    fn supports_placement(&self, kind: VmPlacementKind) -> bool {
        kind == VmPlacementKind::Default || cfg!(target_os = "linux")
    }

    unsafe fn configure_placement(
        &self,
        address: NonNull<u8>,
        length: usize,
        placement: VmPlacement<'_>,
    ) -> Result<(), VmPlacementError> {
        #[cfg(target_os = "linux")]
        {
            let mode = match placement {
                VmPlacement::Default => Placement::Default,
                VmPlacement::LocalAtFault => Placement::Local,
                VmPlacement::Preferred(n) => Placement::Preferred(n),
                VmPlacement::Bind(words) => Placement::Bind(words),
                VmPlacement::Interleave(words) => Placement::Interleave(words),
            };
            let bytes = NonZeroUsize::new(length).expect("nonempty reservation");
            // SAFETY: the caller establishes exclusive control of this whole inactive range.
            unsafe { mode.install(address, bytes) }.map_err(|error| match error {
                InstallError::InvalidMask => VmPlacementError::InvalidNodeMask,
                InstallError::Errno(_) | InstallError::UnexpectedResult => {
                    VmPlacementError::Backend
                }
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (address, length);
            match placement {
                VmPlacement::Default => Ok(()),
                _ => Err(VmPlacementError::Unsupported),
            }
        }
    }

    fn query_placement(
        &self,
        address: NonNull<u8>,
        page_size: usize,
    ) -> Result<usize, VmPlacementQueryError> {
        #[cfg(target_os = "linux")]
        {
            let aligned = address.as_ptr().map_addr(|addr| addr & !(page_size - 1));
            let page = NonNull::new(aligned).ok_or(VmPlacementQueryError::Unavailable)?;
            Placement::query(page).map_err(|_| VmPlacementQueryError::Unavailable)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (address, page_size);
            Err(VmPlacementQueryError::Unsupported)
        }
    }
}
