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

pub(super) enum ReserveResult {
    Reserved(NonNull<u8>),
    Failed,
    #[cfg(any(target_os = "linux", target_os = "android", test))]
    Unknown,
}

/// This backend always visits exactly one page at a time. An uncertain
/// failure is not proof that a page retained its old permissions or contents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PageResult {
    Complete,
    Failed { uncertain: bool },
}

impl PageResult {
    fn native(succeeded: bool) -> Self {
        if succeeded {
            Self::Complete
        } else {
            Self::Failed { uncertain: true }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ReleaseResult {
    Released,
    Failed { uncertain: bool },
}

impl ReleaseResult {
    fn native(succeeded: bool) -> Self {
        if succeeded {
            Self::Released
        } else {
            Self::Failed { uncertain: true }
        }
    }
}

/// Operations shared by native VM backends and deterministic failure test backends.
///
/// # Safety
/// A successful reservation is unique and remains mapped until release.
/// Completed activation guarantees writable storage; a failed operation
/// must report uncertainty unless it proves the previous state unchanged.
/// Backends must not unwind or retain borrowed state.
pub(super) unsafe trait VmBackend: Sync {
    fn page_size(&self) -> Option<usize>;

    fn reserve(&self, length: usize) -> ReserveResult;

    fn commit(&self, address: NonNull<u8>, length: usize) -> PageResult;

    fn decommit(&self, address: NonNull<u8>, length: usize) -> PageResult;

    fn release(&self, address: NonNull<u8>, length: usize) -> ReleaseResult;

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
struct PlacementCall {
    mode: c_int,
    mask: *mut usize,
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
// SAFETY: Only fresh process mappings are reserved. Activation and discard
// report unknown effects on any platform failure.
unsafe impl VmBackend for NativeBackend {
    fn page_size(&self) -> Option<usize> {
        let size = unsafe { getpagesize() };
        usize::try_from(size).ok().filter(|size| *size != 0)
    }

    fn reserve(&self, length: usize) -> ReserveResult {
        const PROT_NONE: c_int = 0;
        const MAP_PRIVATE: c_int = 0x02;
        const MAP_ANONYMOUS: c_int = 0x20;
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
        if address as isize == -1 {
            ReserveResult::Failed
        } else if let Some(base) = NonNull::new(address.cast()) {
            ReserveResult::Reserved(base)
        } else {
            // A successful mapping at address zero is not MAP_FAILED. It cannot
            // back a Rust extent; a failed cleanup must not refund its V ticket.
            // SAFETY: mmap just reserved this exact range and it has not escaped.
            if unsafe { munmap(address, length) } == 0 {
                ReserveResult::Failed
            } else {
                ReserveResult::Unknown
            }
        }
    }

    fn commit(&self, address: NonNull<u8>, length: usize) -> PageResult {
        const PROT_READ: c_int = 0x1;
        const PROT_WRITE: c_int = 0x2;
        PageResult::native(unsafe {
            mprotect(address.as_ptr().cast(), length, PROT_READ | PROT_WRITE) == 0
        })
    }

    fn decommit(&self, address: NonNull<u8>, length: usize) -> PageResult {
        const MADV_DONTNEED: c_int = 4;
        PageResult::native(unsafe { madvise(address.as_ptr().cast(), length, MADV_DONTNEED) == 0 })
    }

    fn release(&self, address: NonNull<u8>, length: usize) -> ReleaseResult {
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
// SAFETY: Only fresh process mappings are reserved. Activation and discard
// report unknown effects on any platform failure.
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

    fn reserve(&self, length: usize) -> ReserveResult {
        const MEM_RESERVE: u32 = 0x2000;
        const PAGE_NOACCESS: u32 = 0x01;
        let address = unsafe { virtual_alloc(null_mut(), length, MEM_RESERVE, PAGE_NOACCESS) };
        NonNull::new(address.cast()).map_or(ReserveResult::Failed, ReserveResult::Reserved)
    }

    fn commit(&self, address: NonNull<u8>, length: usize) -> PageResult {
        const MEM_COMMIT: u32 = 0x1000;
        const PAGE_READWRITE: u32 = 0x04;
        PageResult::native(unsafe {
            virtual_alloc(address.as_ptr().cast(), length, MEM_COMMIT, PAGE_READWRITE)
                == address.as_ptr().cast()
        })
    }

    fn decommit(&self, address: NonNull<u8>, length: usize) -> PageResult {
        const MEM_DECOMMIT: u32 = 0x4000;
        PageResult::native(unsafe {
            virtual_free(address.as_ptr().cast(), length, MEM_DECOMMIT) != 0
        })
    }

    fn release(&self, address: NonNull<u8>, _length: usize) -> ReleaseResult {
        const MEM_RELEASE: u32 = 0x8000;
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
fn configure_linux_placement(
    address: NonNull<u8>,
    length: usize,
    placement: VmPlacement<'_>,
) -> Result<(), VmPlacementError> {
    const MPOL_DEFAULT: c_int = 0;
    const MPOL_PREFERRED: c_int = 1;
    const MPOL_BIND: c_int = 2;
    const MPOL_INTERLEAVE: c_int = 3;
    const MPOL_LOCAL: c_int = 4;
    const MPOL_F_STATIC_NODES: c_int = 1 << 15;
    const MAX_NODE_MASK_BITS: usize = 4096;
    const MASK_WORDS: usize = MAX_NODE_MASK_BITS / usize::BITS as usize;
    const SYS_MBIND: c_long = if cfg!(target_arch = "x86_64") {
        237
    } else {
        235
    };

    let mut preferred_mask = [0usize; MASK_WORDS];
    let call = match placement {
        VmPlacement::Default => PlacementCall {
            mode: MPOL_DEFAULT,
            mask: null_mut(),
            maxnode: 0,
        },
        VmPlacement::LocalAtFault => PlacementCall {
            mode: MPOL_LOCAL,
            mask: null_mut(),
            maxnode: 0,
        },
        VmPlacement::Preferred(node) => {
            if node >= MAX_NODE_MASK_BITS {
                return Err(VmPlacementError::InvalidNodeMask);
            }
            let word = node / usize::BITS as usize;
            preferred_mask[word] = 1usize << (node % usize::BITS as usize);
            PlacementCall {
                mode: MPOL_PREFERRED | MPOL_F_STATIC_NODES,
                mask: preferred_mask.as_mut_ptr(),
                maxnode: node + 1,
            }
        }
        VmPlacement::Bind(mask) | VmPlacement::Interleave(mask) => {
            let Some(last_word) = mask.last().copied() else {
                return Err(VmPlacementError::InvalidNodeMask);
            };
            if mask.len() > MASK_WORDS || last_word == 0 {
                return Err(VmPlacementError::InvalidNodeMask);
            }
            let maxnode = (mask.len() - 1)
                .checked_mul(usize::BITS as usize)
                .and_then(|offset| {
                    offset.checked_add(usize::BITS as usize - last_word.leading_zeros() as usize)
                })
                .ok_or(VmPlacementError::InvalidNodeMask)?;
            let mode = match placement.kind() {
                VmPlacementKind::Bind => MPOL_BIND,
                VmPlacementKind::Interleave => MPOL_INTERLEAVE,
                _ => return Err(VmPlacementError::InvalidNodeMask),
            };
            PlacementCall {
                mode: mode | MPOL_F_STATIC_NODES,
                mask: mask.as_ptr().cast_mut(),
                maxnode,
            }
        }
    };
    // SAFETY: The address range is a live reservation owned by VmSource; the mask is either null
    // or a valid caller-owned bitset for this synchronous syscall, and maxnode bounds its reads.
    let result = unsafe {
        syscall(
            SYS_MBIND,
            address.as_ptr().cast::<c_void>(),
            length,
            call.mode,
            call.mask,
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
    let page_start = (address.as_ptr() as usize / page_size) * page_size;
    let mut page = page_start as *mut c_void;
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
