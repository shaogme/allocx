use core::arch::x86_64::{__cpuid_count, _xgetbv};

#[cfg(all(target_os = "linux", target_env = "musl"))]
use core::arch::asm;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
use core::mem::{align_of, offset_of, size_of};

/// Current-thread instruction observations. Nothing here establishes the
/// process-wide scope or lifetime of the results.
pub struct Local;

impl Local {
    /// Read the maximum basic CPUID leaf.
    ///
    /// # Safety
    /// CPUID must be permitted throughout the observation on this thread.
    /// On Linux musl the host must first obtain exactly 1 from `cpuid_permission`.
    #[inline]
    pub unsafe fn max_leaf() -> u32 {
        __cpuid_count(0, 0).eax
    }

    /// Read CPUID.1:ECX,EDX.
    ///
    /// # Safety
    /// As for `max_leaf`; basic leaf 1 must be supported.
    #[inline]
    pub unsafe fn signature() -> (u32, u32) {
        let leaf = __cpuid_count(1, 0);
        (leaf.ecx, leaf.edx)
    }

    /// Read CPUID.7.0:EBX.
    ///
    /// # Safety
    /// As for `max_leaf`; basic leaf 7 must be supported.
    #[inline]
    pub unsafe fn extended() -> u32 {
        __cpuid_count(7, 0).ebx
    }

    /// Read XCR0, not an arbitrary XCR.
    ///
    /// # Safety
    /// The caller must have established XSAVE, OSXSAVE and AVX on the
    /// executing CPU; the instruction and observations must remain valid.
    #[inline]
    pub unsafe fn xcr0() -> u64 {
        // SAFETY: Caller-established instruction availability and OS enablement.
        unsafe { _xgetbv(0) }
    }

    /// Read the unmodified ARCH_GET_CPUID syscall result without touching errno.
    ///
    /// # Safety
    /// The host must permit a faithful, returning arch_prctl syscall on this
    /// thread; in particular a seccomp trap, kill or forged approval is invalid.
    #[cfg(all(target_os = "linux", target_env = "musl"))]
    pub unsafe fn cpuid_permission() -> isize {
        const SYS_ARCH_PRCTL: isize = 158;
        const ARCH_GET_CPUID: usize = 0x1011;
        let result: isize;
        // SAFETY: Linux LP64, no memory arguments. rcx/r11 are clobbered by syscall.
        unsafe {
            asm!(
                "syscall",
                inlateout("rax") SYS_ARCH_PRCTL => result,
                in("rdi") ARCH_GET_CPUID,
                in("rsi") 0usize,
                lateout("rcx") _,
                lateout("r11") _,
                options(nostack)
            );
        }
        result
    }
}

/// A copy of the public cpuid_feature ABI in bits/platform/x86.h. Both
/// register sets are observations, not an authorization to execute code.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GlibcLeaf {
    /// Present register bits, EAX, EBX, ECX, EDX.
    pub cpuid: [u32; 4],
    /// Active register bits in the same order; not a synthetic XCR0 value.
    pub active: [u32; 4],
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
const _: () = {
    assert!(size_of::<GlibcLeaf>() == 32);
    assert!(align_of::<GlibcLeaf>() == 4);
    assert!(offset_of!(GlibcLeaf, cpuid) == 0);
    assert!(offset_of!(GlibcLeaf, active) == 16);
};

#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    not(target_feature = "crt-static"),
    allocx_glibc_2_33
))]
#[link(name = "c")]
unsafe extern "C" {
    fn __x86_get_cpuid_feature_leaf(index: u32) -> *const GlibcLeaf;
}

/// Restricted loader table reads. Only an opted-in dynamically linked sys
/// artifact can reference GLIBC_2.33; a consumer-only cfg cannot enable it.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub struct Glibc;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
impl Glibc {
    /// Whether this sys artifact includes the dynamic GLIBC_2.33 binding.
    pub const fn available() -> bool {
        cfg!(all(not(target_feature = "crt-static"), allocx_glibc_2_33))
    }

    /// Read the loader's CPUID.1 snapshot if the provider was compiled.
    ///
    /// # Safety
    /// The process must use an authentic initialized glibc runtime, with
    /// the public 2.33+ immutable feature-table ABI when the binding exists.
    pub unsafe fn signature() -> Option<GlibcLeaf> {
        // SAFETY: Index 0 is CPUID_INDEX_1.
        unsafe { Self::read(0) }
    }

    /// Read the separate CPUID.7.0 snapshot.
    ///
    /// # Safety
    /// Same runtime and lifetime requirements as `signature`.
    pub unsafe fn extended() -> Option<GlibcLeaf> {
        // SAFETY: Index 1 is CPUID_INDEX_7.
        unsafe { Self::read(1) }
    }

    unsafe fn read(index: u32) -> Option<GlibcLeaf> {
        cfg_select! {
            all(not(target_feature = "crt-static"), allocx_glibc_2_33) => {
                // SAFETY: The public ABI exposes a persistent initialized leaf.
                // We select only its two reviewed indices and retain no pointer.
                unsafe { __x86_get_cpuid_feature_leaf(index).as_ref().copied() }
            }
            _ => {
                let _ = index;
                None
            }
        }
    }
}
