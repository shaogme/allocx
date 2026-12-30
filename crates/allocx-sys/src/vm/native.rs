use core::{
    ffi::c_void,
    num::NonZeroUsize,
    ptr::{NonNull, null_mut},
};

#[cfg(any(target_os = "linux", target_os = "android"))]
use crate::errno::Errno;
#[cfg(any(target_os = "linux", target_os = "android"))]
use core::ffi::{c_int, c_long};

#[cfg(target_os = "windows")]
use crate::win32::LastError;

#[cfg(any(target_os = "linux", target_os = "android"))]
#[link(name = "c")]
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

#[cfg(target_os = "windows")]
#[repr(C)]
struct SystemInfo {
    processor_information: u32,
    page_size: u32,
    minimum_application_address: *mut c_void,
    maximum_application_address: *mut c_void,
    active_processor_mask: usize,
    number_of_processors: u32,
    processor_type: u32,
    allocation_granularity: u32,
    processor_level: u16,
    processor_revision: u16,
}

// SYSTEM_INFO, Win64: the OEM ID/processor-architecture union occupies a DWORD.
#[cfg(target_os = "windows")]
const _: () = {
    use core::mem::{align_of, offset_of, size_of};

    assert!(size_of::<SystemInfo>() == 48 && align_of::<SystemInfo>() == 8);
    assert!(offset_of!(SystemInfo, page_size) == 4);
    assert!(offset_of!(SystemInfo, minimum_application_address) == 8);
    assert!(offset_of!(SystemInfo, maximum_application_address) == 16);
    assert!(offset_of!(SystemInfo, active_processor_mask) == 24);
    assert!(offset_of!(SystemInfo, number_of_processors) == 32);
    assert!(offset_of!(SystemInfo, processor_type) == 36);
    assert!(offset_of!(SystemInfo, allocation_granularity) == 40);
    assert!(offset_of!(SystemInfo, processor_level) == 44);
    assert!(offset_of!(SystemInfo, processor_revision) == 46);
};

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

/// The documented failure channel, or a result which did not match the protocol.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cause {
    /// The thread's errno captured immediately on a POSIX failure.
    Posix(i32),
    /// The whole DWORD captured immediately on a Win32 failure.
    Win32(u32),
    /// The native result has no documented error code.
    UnexpectedResult,
}

/// A diagnostic is not a receipt for a resource.
#[derive(Debug, Eq, PartialEq)]
pub enum ReserveFailure {
    /// No mapping remains, including after a confirmed cleanup of a zero address.
    NoMapping(Cause),
    /// A successful zero-address mapping could not be confirmed released. No retry ticket exists.
    OwnershipUnknown(Cause),
}

/// A failed whole release provides no evidence that a retry is safe.
#[derive(Debug, Eq, PartialEq)]
pub struct ReleaseUnknown(pub Cause);

/// Original base and exact requested byte length. Not a Rust allocation, lease or slice.
/// There is no implicit OS call on drop. The owner must retire or transfer this ticket.
#[derive(Debug)]
#[must_use]
pub struct RawReservation {
    base: NonNull<u8>,
    bytes: NonZeroUsize,
}

/// A byte range to be submitted as one OS transition. Not a writable lease.
pub struct ByteSpan {
    base: NonNull<u8>,
    bytes: NonZeroUsize,
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn posix_result(result: c_int) -> Result<(), Cause> {
    match result {
        0 => Ok(()),
        -1 => Err(Cause::Posix(Errno::last())),
        _ => Err(Cause::UnexpectedResult),
    }
}

#[cfg(any(target_os = "linux", target_os = "android", test))]
fn mapped(
    base: *mut c_void,
    bytes: NonZeroUsize,
    errno: impl FnOnce() -> i32,
    clean: impl FnOnce(*mut c_void, NonZeroUsize) -> Result<(), Cause>,
) -> Result<RawReservation, ReserveFailure> {
    if base.addr() == usize::MAX {
        return Err(ReserveFailure::NoMapping(Cause::Posix(errno())));
    }
    match NonNull::new(base.cast()) {
        Some(base) => Ok(RawReservation { base, bytes }),
        None => match clean(base, bytes) {
            Ok(()) => Err(ReserveFailure::NoMapping(Cause::UnexpectedResult)),
            Err(cause) => Err(ReserveFailure::OwnershipUnknown(cause)),
        },
    }
}

#[cfg(any(target_os = "windows", test))]
fn committed(
    expected: NonNull<u8>,
    actual: *mut c_void,
    last: impl FnOnce() -> u32,
) -> Result<(), Cause> {
    if actual.is_null() {
        Err(Cause::Win32(last()))
    } else if actual == expected.as_ptr().cast() {
        Ok(())
    } else {
        Err(Cause::UnexpectedResult)
    }
}

impl RawReservation {
    /// Native protection page size, not Windows reservation allocation granularity.
    pub fn page_size() -> Result<NonZeroUsize, Cause> {
        // SAFETY: getpagesize takes no arguments and has no documented errno failure.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let size = usize::try_from(unsafe { getpagesize() }).ok();
        #[cfg(target_os = "windows")]
        let size = {
            use core::mem::MaybeUninit;

            let mut info = MaybeUninit::<SystemInfo>::uninit();
            // SAFETY: this void API initializes a full, correctly aligned SYSTEM_INFO.
            Some(unsafe {
                get_system_info(info.as_mut_ptr());
                info.assume_init().page_size as usize
            })
        };
        size.and_then(NonZeroUsize::new)
            .ok_or(Cause::UnexpectedResult)
    }

    /// Reserve private, inaccessible storage; commit and first touch are separate.
    pub fn reserve(bytes: NonZeroUsize) -> Result<Self, ReserveFailure> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            const PROT_NONE: c_int = 0;
            const MAP_PRIVATE: c_int = 2;
            const MAP_ANONYMOUS: c_int = 0x20;
            // SAFETY: Kernel-selected address; anonymous allocation does not access a file.
            let base = unsafe {
                mmap(
                    null_mut(),
                    bytes.get(),
                    PROT_NONE,
                    MAP_PRIVATE | MAP_ANONYMOUS,
                    -1,
                    0,
                )
            };
            mapped(base, bytes, Errno::last, |zero, length| {
                // SAFETY: the successful zero-address mapping has not been handed out.
                posix_result(unsafe { munmap(zero, length.get()) })
            })
        }
        #[cfg(target_os = "windows")]
        {
            const MEM_RESERVE: u32 = 0x2000;
            const PAGE_NOACCESS: u32 = 1;
            // SAFETY: Windows chooses a new region; no pages are committed.
            let base =
                unsafe { virtual_alloc(null_mut(), bytes.get(), MEM_RESERVE, PAGE_NOACCESS) };
            match NonNull::new(base.cast()) {
                Some(base) => Ok(Self { base, bytes }),
                // SAFETY: NULL is the documented VirtualAlloc failure return.
                None => Err(ReserveFailure::NoMapping(Cause::Win32(LastError::get()))),
            }
        }
    }

    /// Transfers the one release responsibility to an owner which stores its components.
    pub fn into_raw_parts(self) -> (NonNull<u8>, NonZeroUsize) {
        (self.base, self.bytes)
    }

    /// Reconstitutes a transferred release responsibility; does not validate an address.
    ///
    /// # Safety
    /// Both parts must come from the same consumed native ticket. It must never
    /// have been released, presumed lost, or reconstituted elsewhere; the caller
    /// transfers its original exclusive authority to the returned receipt.
    pub unsafe fn from_raw_parts(base: NonNull<u8>, bytes: NonZeroUsize) -> Self {
        Self { base, bytes }
    }

    /// Retire the entire reservation, consuming the only release ticket on either outcome.
    ///
    /// # Safety
    /// No active aliases/leases or concurrent page operations. The original
    /// reservation must still be wholly owned and unmodified in extent.
    pub unsafe fn release(self) -> Result<(), ReleaseUnknown> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            // SAFETY: the ticket holds the original successful mmap arguments.
            posix_result(unsafe { munmap(self.base.as_ptr().cast(), self.bytes.get()) })
                .map_err(ReleaseUnknown)
        }
        #[cfg(target_os = "windows")]
        {
            const MEM_RELEASE: u32 = 0x8000;
            // SAFETY: MEM_RELEASE requires exactly the original base and zero size.
            if unsafe { virtual_free(self.base.as_ptr().cast(), 0, MEM_RELEASE) } == 0 {
                // SAFETY: FALSE is a documented failure; do not read stale errors on success.
                Err(ReleaseUnknown(Cause::Win32(LastError::get())))
            } else {
                Ok(())
            }
        }
    }
}

impl ByteSpan {
    /// Describes a nonempty page span without creating any Rust references.
    ///
    /// # Safety
    /// The base retains the live reservation's provenance; both base and length
    /// are page-aligned. The span must be within that original live reservation,
    /// with no overflow or implicit inclusion of neighboring pages.
    pub unsafe fn new(base: NonNull<u8>, bytes: NonZeroUsize) -> Self {
        Self { base, bytes }
    }

    /// Request read/write access. Failure is not proof that no page changed.
    ///
    /// # Safety
    /// The reservation remains owned, the pages are inactive or isolated, and
    /// no leases or concurrent operations can observe a partial transition.
    pub unsafe fn commit(self) -> Result<(), Cause> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            const PROT_READ: c_int = 1;
            const PROT_WRITE: c_int = 2;
            // SAFETY: receives the exact exclusively controlled span.
            posix_result(unsafe {
                mprotect(
                    self.base.as_ptr().cast(),
                    self.bytes.get(),
                    PROT_READ | PROT_WRITE,
                )
            })
        }
        #[cfg(target_os = "windows")]
        {
            const MEM_COMMIT: u32 = 0x1000;
            const PAGE_READWRITE: u32 = 4;
            // SAFETY: the aligned subspan is exclusively owned and reserved.
            let base = unsafe {
                virtual_alloc(
                    self.base.as_ptr().cast(),
                    self.bytes.get(),
                    MEM_COMMIT,
                    PAGE_READWRITE,
                )
            };
            // SAFETY: GetLastError is sampled only on the documented NULL failure.
            committed(self.base, base, LastError::get)
        }
    }

    /// Request discard/decommit. POSIX MADV_DONTNEED is not PROT_NONE.
    ///
    /// # Safety
    /// Still-owned committed-free pages, no live users and no concurrent
    /// operations. The owner must not rely on old bytes or assume a failed
    /// batch left every page unchanged.
    pub unsafe fn discard(self) -> Result<(), Cause> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            const MADV_DONTNEED: c_int = 4;
            // SAFETY: discard of exactly these unleased pages was authorized.
            posix_result(unsafe {
                madvise(self.base.as_ptr().cast(), self.bytes.get(), MADV_DONTNEED)
            })
        }
        #[cfg(target_os = "windows")]
        {
            const MEM_DECOMMIT: u32 = 0x4000;
            // SAFETY: nonzero length never selects the whole-reservation special form.
            if unsafe { virtual_free(self.base.as_ptr().cast(), self.bytes.get(), MEM_DECOMMIT) }
                == 0
            {
                // SAFETY: FALSE is the documented failure return.
                Err(Cause::Win32(LastError::get()))
            } else {
                Ok(())
            }
        }
    }
}

#[cfg(test)]
#[test]
fn mapping_sentinels_carry_distinct_ownership_evidence() {
    use core::ptr::without_provenance_mut;

    let n = NonZeroUsize::new(12288).expect("nonzero");
    let failed = mapped(
        without_provenance_mut(usize::MAX),
        n,
        || 12,
        |_, _| panic!("MAP_FAILED is not owned"),
    );
    assert_eq!(
        failed.expect_err("failed mapping"),
        ReserveFailure::NoMapping(Cause::Posix(12))
    );
    let mut calls = 0;
    for result in [Ok(()), Err(Cause::Posix(22))] {
        let failure = mapped(
            null_mut(),
            n,
            || panic!("mmap at zero succeeded"),
            |ptr, len| {
                calls += 1;
                assert!(ptr.is_null());
                assert_eq!(len, n);
                result
            },
        );
        assert_eq!(
            failure.expect_err("zero mapping"),
            match result {
                Ok(()) => ReserveFailure::NoMapping(Cause::UnexpectedResult),
                Err(cause) => ReserveFailure::OwnershipUnknown(cause),
            }
        );
    }
    assert_eq!(calls, 2);
    let mut byte = 0u8;
    let ptr = NonNull::from_mut(&mut byte);
    let ticket = mapped(
        ptr.as_ptr().cast(),
        n,
        || panic!("no errno"),
        |_, _| panic!("no unmap"),
    )
    .expect("non-null");
    assert_eq!(ticket.into_raw_parts(), (ptr, n));
}

#[cfg(test)]
#[test]
fn windows_commit_checks_exact_address_and_samples_errors_only_on_null() {
    let mut bytes = [0u8; 2];
    let ptr = NonNull::from_mut(&mut bytes[0]);
    assert_eq!(
        committed(ptr, ptr.as_ptr().cast(), || panic!("stale")),
        Ok(())
    );
    assert_eq!(
        committed(ptr, bytes.as_mut_ptr().wrapping_add(1).cast(), || panic!(
            "no error code"
        )),
        Err(Cause::UnexpectedResult)
    );
    for code in [0, u32::MAX, 0x8000_0000] {
        assert_eq!(committed(ptr, null_mut(), || code), Err(Cause::Win32(code)));
    }
}

#[cfg(all(test, not(miri)))]
#[test]
fn native_subspan_discard_and_exact_original_ticket_release() {
    let page = RawReservation::page_size().expect("native page");
    let n = NonZeroUsize::new(page.get().checked_mul(3).expect("short region")).expect("nonzero");
    let (base, bytes) = RawReservation::reserve(n)
        .expect("reserve")
        .into_raw_parts();
    assert_eq!(bytes, n);
    let middle = NonNull::new(base.as_ptr().wrapping_add(page.get())).expect("middle page");
    // SAFETY: the middle page is within our private, three-page untouched reservation.
    unsafe {
        ByteSpan::new(middle, page).commit().expect("activate");
        middle.as_ptr().write_volatile(0xbd);
        assert_eq!(middle.as_ptr().read_volatile(), 0xbd);
        ByteSpan::new(middle, page).discard().expect("discard");
        ByteSpan::new(middle, page).commit().expect("reactivate");
        middle.as_ptr().write_volatile(0x62);
        assert_eq!(middle.as_ptr().read_volatile(), 0x62);
        RawReservation::from_raw_parts(base, bytes)
            .release()
            .expect("original base/length");
    }
}

#[cfg(all(test, not(miri), any(target_os = "linux", target_os = "android")))]
#[test]
fn oversized_native_mmap_reports_thread_errno_without_ownership() {
    let failed =
        RawReservation::reserve(NonZeroUsize::MAX).expect_err("cannot map entire address space");
    assert!(matches!(failed, ReserveFailure::NoMapping(Cause::Posix(code)) if code > 0));
}
