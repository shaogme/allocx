use core::ptr::{NonNull, null_mut};

use crate::protocol::{VmPlacement, VmPlacementError, VmPlacementKind, VmPlacementQueryError};

#[cfg(any(target_os = "linux", target_os = "android"))]
use core::ffi::{c_int, c_long, c_void};

#[cfg(target_os = "windows")]
use core::ffi::c_void;

#[cfg(any(target_os = "linux", target_os = "android"))]
unsafe extern "C" {
    fn getpagesize() -> c_int;
    fn mmap(
        address: *mut c_void,
        length: usize,
        protection: c_int,
        flags: c_int,
        descriptor: c_int,
        offset: c_long,
    ) -> *mut c_void;
    fn mprotect(address: *mut c_void, length: usize, protection: c_int) -> c_int;
    fn madvise(address: *mut c_void, length: usize, advice: c_int) -> c_int;
    fn munmap(address: *mut c_void, length: usize) -> c_int;
}

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
}

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
unsafe extern "system" {
    #[link_name = "GetSystemInfo"]
    fn get_system_info(information: *mut SystemInfo);
    #[link_name = "VirtualAlloc"]
    fn virtual_alloc(
        address: *mut c_void,
        size: usize,
        allocation_type: u32,
        protection: u32,
    ) -> *mut c_void;
    #[link_name = "VirtualFree"]
    fn virtual_free(address: *mut c_void, size: usize, free_type: u32) -> i32;
}

#[cfg(target_os = "windows")]
#[repr(C)]
struct SystemInfo {
    _processor_information: u32,
    page_size: u32,
    _minimum_application_address: *mut c_void,
    _maximum_application_address: *mut c_void,
    _active_processor_mask: usize,
    _number_of_processors: u32,
    _processor_type: u32,
    _allocation_granularity: u32,
    _processor_level: u16,
    _processor_revision: u16,
}

/// A failure is evidence only for a confirmed prefix and an unknown band.
/// Any remaining suffix is *proven* unchanged by the backend.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BatchResult {
    Complete,
    Failed { confirmed: usize, uncertain: usize },
}

impl BatchResult {
    fn native(success: bool, pages: usize) -> Self {
        if success {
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

impl ReleaseResult {
    fn native(success: bool) -> Self {
        if success {
            Self::Released
        } else {
            Self::Failed { still_owned: false }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ReserveFailure {
    Denied,
    #[cfg(any(target_os = "linux", target_os = "android", test))]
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

    fn configure_placement(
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

#[cfg(target_os = "linux")]
const MASK_BITS: usize = 4096;

#[cfg(target_os = "linux")]
const MASK_WORDS: usize = MASK_BITS / usize::BITS as usize;

#[cfg(target_os = "linux")]
struct PlacementCall {
    mode: c_int,
    mask: [usize; MASK_WORDS + 1],
    maxnode: usize,
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) struct NativeBackend;

#[cfg(target_os = "windows")]
pub(super) struct NativeBackend;

static NATIVE_BACKEND: NativeBackend = NativeBackend;

impl NativeBackend {
    pub(super) const fn instance() -> &'static dyn VmBackend {
        &NATIVE_BACKEND
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
// SAFETY: Native anonymous/private reservations never publish storage before
// activation. Unqualified failures isolate the full batch or forget ownership.
unsafe impl VmBackend for NativeBackend {
    fn page_size(&self) -> Option<usize> {
        let size = unsafe { getpagesize() };
        usize::try_from(size).ok().filter(|size| *size != 0)
    }

    fn reserve(&self, length: usize) -> Result<NonNull<u8>, ReserveFailure> {
        const PROT_NONE: c_int = 0;
        const MAP_PRIVATE: c_int = 0x02;
        const MAP_ANONYMOUS: c_int = 0x20;
        // SAFETY: The OS chooses a nonoverlapping private anonymous reservation.
        let address = unsafe {
            mmap(
                null_mut(),
                length,
                PROT_NONE,
                MAP_PRIVATE | MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if address.addr() == usize::MAX {
            return Err(ReserveFailure::Denied);
        }
        if let Some(base) = NonNull::new(address.cast()) {
            return Ok(base);
        }
        // SAFETY: Even an unusable successful mapping at zero must be relinquished once.
        if unsafe { munmap(address, length) } == 0 {
            Err(ReserveFailure::Denied)
        } else {
            Err(ReserveFailure::OwnershipLost)
        }
    }

    unsafe fn commit(&self, address: NonNull<u8>, length: usize, pages: usize) -> BatchResult {
        const PROT_READ: c_int = 0x1;
        const PROT_WRITE: c_int = 0x2;
        // SAFETY: Only a caller-proven R/Q span in our original reservation.
        BatchResult::native(
            unsafe { mprotect(address.as_ptr().cast(), length, PROT_READ | PROT_WRITE) == 0 },
            pages,
        )
    }

    unsafe fn decommit(&self, address: NonNull<u8>, length: usize, pages: usize) -> BatchResult {
        const MADV_DONTNEED: c_int = 4;
        // SAFETY: The caller established a complete range of unleased C pages.
        BatchResult::native(
            unsafe { madvise(address.as_ptr().cast(), length, MADV_DONTNEED) == 0 },
            pages,
        )
    }

    unsafe fn release(&self, address: NonNull<u8>, length: usize) -> ReleaseResult {
        // SAFETY: This is the exact mapping, with neither leases nor a prior uncertain release.
        ReleaseResult::native(unsafe { munmap(address.as_ptr().cast(), length) == 0 })
    }

    fn supports_placement(&self, kind: VmPlacementKind) -> bool {
        match kind {
            VmPlacementKind::Default => true,
            VmPlacementKind::LocalAtFault
            | VmPlacementKind::Preferred
            | VmPlacementKind::Bind
            | VmPlacementKind::Interleave => cfg!(target_os = "linux"),
        }
    }

    fn configure_placement(
        &self,
        address: NonNull<u8>,
        length: usize,
        placement: VmPlacement<'_>,
    ) -> Result<(), VmPlacementError> {
        #[cfg(target_os = "linux")]
        {
            configure_linux_placement(address, length, placement)
        }
        #[cfg(target_os = "android")]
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
            query_linux_placement(address, page_size)
        }
        #[cfg(target_os = "android")]
        {
            let _ = (address, page_size);
            Err(VmPlacementQueryError::Unsupported)
        }
    }
}

#[cfg(target_os = "windows")]
// SAFETY: Native anonymous/private reservations never publish storage before
// activation. Unqualified failures isolate the full batch or forget ownership.
unsafe impl VmBackend for NativeBackend {
    fn page_size(&self) -> Option<usize> {
        let mut information = SystemInfo {
            _processor_information: 0,
            page_size: 0,
            _minimum_application_address: null_mut(),
            _maximum_application_address: null_mut(),
            _active_processor_mask: 0,
            _number_of_processors: 0,
            _processor_type: 0,
            _allocation_granularity: 0,
            _processor_level: 0,
            _processor_revision: 0,
        };
        unsafe { get_system_info(&mut information) };
        usize::try_from(information.page_size)
            .ok()
            .filter(|size| *size != 0)
    }

    fn reserve(&self, length: usize) -> Result<NonNull<u8>, ReserveFailure> {
        const MEM_RESERVE: u32 = 0x2000;
        const PAGE_NOACCESS: u32 = 0x01;
        let address = unsafe { virtual_alloc(null_mut(), length, MEM_RESERVE, PAGE_NOACCESS) };
        NonNull::new(address.cast()).ok_or(ReserveFailure::Denied)
    }

    unsafe fn commit(&self, address: NonNull<u8>, length: usize, pages: usize) -> BatchResult {
        const MEM_COMMIT: u32 = 0x1000;
        const PAGE_READWRITE: u32 = 0x04;
        // SAFETY: The caller proved the span is reserved and unleased.
        BatchResult::native(
            unsafe {
                virtual_alloc(address.as_ptr().cast(), length, MEM_COMMIT, PAGE_READWRITE)
                    == address.as_ptr().cast()
            },
            pages,
        )
    }

    unsafe fn decommit(&self, address: NonNull<u8>, length: usize, pages: usize) -> BatchResult {
        const MEM_DECOMMIT: u32 = 0x4000;
        // SAFETY: In particular length is nonzero, so this cannot discard an entire
        // reservation via the zero-length form of MEM_DECOMMIT.
        BatchResult::native(
            unsafe { virtual_free(address.as_ptr().cast(), length, MEM_DECOMMIT) != 0 },
            pages,
        )
    }

    unsafe fn release(&self, address: NonNull<u8>, _length: usize) -> ReleaseResult {
        const MEM_RELEASE: u32 = 0x8000;
        // SAFETY: Original base only, whole-reservation release uses size zero.
        ReleaseResult::native(unsafe { virtual_free(address.as_ptr().cast(), 0, MEM_RELEASE) != 0 })
    }

    fn supports_placement(&self, kind: VmPlacementKind) -> bool {
        kind == VmPlacementKind::Default
    }

    fn configure_placement(
        &self,
        _address: NonNull<u8>,
        _length: usize,
        placement: VmPlacement<'_>,
    ) -> Result<(), VmPlacementError> {
        match placement {
            VmPlacement::Default => Ok(()),
            _ => Err(VmPlacementError::Unsupported),
        }
    }

    fn query_placement(
        &self,
        _address: NonNull<u8>,
        _page_size: usize,
    ) -> Result<usize, VmPlacementQueryError> {
        Err(VmPlacementQueryError::Unsupported)
    }
}

#[cfg(target_os = "linux")]
fn placement_call(placement: VmPlacement<'_>) -> Result<PlacementCall, VmPlacementError> {
    const MPOL_DEFAULT: c_int = 0;
    const MPOL_PREFERRED: c_int = 1;
    const MPOL_BIND: c_int = 2;
    const MPOL_INTERLEAVE: c_int = 3;
    const MPOL_LOCAL: c_int = 4;
    const MPOL_F_STATIC_NODES: c_int = 1 << 15;
    let mut mask = [0; MASK_WORDS + 1];
    let (mode, bits) = match placement {
        VmPlacement::Default => (MPOL_DEFAULT, 0),
        VmPlacement::LocalAtFault => (MPOL_LOCAL, 0),
        VmPlacement::Preferred(node) => {
            if node >= MASK_BITS {
                return Err(VmPlacementError::InvalidNodeMask);
            }
            mask[node / usize::BITS as usize] = 1usize << (node % usize::BITS as usize);
            (MPOL_PREFERRED | MPOL_F_STATIC_NODES, node + 1)
        }
        VmPlacement::Bind(words) | VmPlacement::Interleave(words) => {
            let Some(&last) = words.last() else {
                return Err(VmPlacementError::InvalidNodeMask);
            };
            if words.len() > MASK_WORDS || last == 0 {
                return Err(VmPlacementError::InvalidNodeMask);
            }
            mask[..words.len()].copy_from_slice(words);
            let mode = if placement.kind() == VmPlacementKind::Bind {
                MPOL_BIND
            } else {
                MPOL_INTERLEAVE
            };
            (
                mode | MPOL_F_STATIC_NODES,
                words.len() * usize::BITS as usize - last.leading_zeros() as usize,
            )
        }
    };
    // Linux get_nodes() decrements maxnode before copying and masking the final
    // word. Include the highest requested bit. Pad a boundary bit with zero even
    // at capacity; no kernel read ever relies on storage beyond a caller slice.
    Ok(PlacementCall {
        mode,
        mask,
        maxnode: if bits == 0 { 0 } else { bits + 1 },
    })
}

#[cfg(target_os = "linux")]
fn configure_linux_placement(
    address: NonNull<u8>,
    length: usize,
    placement: VmPlacement<'_>,
) -> Result<(), VmPlacementError> {
    const SYS_MBIND: c_long = if cfg!(target_arch = "x86_64") {
        237
    } else {
        235
    };
    let call = placement_call(placement)?;
    let mask = if call.maxnode == 0 {
        null_mut()
    } else {
        call.mask.as_ptr().cast_mut()
    };
    // SAFETY: The address range is a live reservation owned by VmSource; the mask is either null
    // or a padded local bitset for this synchronous syscall, and maxnode bounds its reads.
    let result = unsafe {
        syscall(
            SYS_MBIND,
            address.as_ptr().cast::<c_void>(),
            length,
            call.mode,
            mask,
            call.maxnode,
            0usize,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(VmPlacementError::Backend)
    }
}

#[cfg(target_os = "linux")]
fn query_linux_placement(
    address: NonNull<u8>,
    page_size: usize,
) -> Result<usize, VmPlacementQueryError> {
    const SYS_MOVE_PAGES: c_long = if cfg!(target_arch = "x86_64") {
        279
    } else {
        239
    };
    let mut page = address
        .as_ptr()
        .map_addr(|addr| addr & !(page_size - 1))
        .cast::<c_void>();
    let mut status = -1;
    // SAFETY: The page-vector and status pointers refer to live stack values for the syscall.
    // The queried address is only passed to the kernel as an address to inspect.
    let result = unsafe {
        syscall(
            SYS_MOVE_PAGES,
            0usize,
            1usize,
            &mut page as *mut *mut c_void,
            null_mut::<c_int>(),
            &mut status as *mut c_int,
            0usize,
        )
    };
    if result < 0 || status < 0 {
        return Err(VmPlacementQueryError::Unavailable);
    }
    usize::try_from(status).map_err(|_| VmPlacementQueryError::Unavailable)
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn linux_mbind_retains_the_highest_bit_across_word_boundaries() {
    for node in [0, 1, 63, 64, 127, 4095] {
        let mut requested = [0usize; MASK_WORDS];
        requested[node / 64] = 1usize << (node % 64);
        let words = &requested[..=node / 64];
        for policy in [
            VmPlacement::Preferred(node),
            VmPlacement::Bind(words),
            VmPlacement::Interleave(words),
        ] {
            let call = placement_call(policy).expect("valid node");
            assert_eq!(call.maxnode - 1, node + 1);
            assert_eq!(&call.mask[..words.len()], words);
            assert_eq!(call.mask[words.len()], 0);
        }
    }
    let pair = placement_call(VmPlacement::Bind(&[3])).expect("two-bit mask");
    assert_eq!(pair.maxnode, 3);
    assert_eq!(pair.mask[0], 3);
    assert_eq!(
        placement_call(VmPlacement::LocalAtFault)
            .expect("local")
            .maxnode,
        0
    );
    assert!(placement_call(VmPlacement::Preferred(4096)).is_err());
    assert!(placement_call(VmPlacement::Bind(&[1, 0])).is_err());
}
