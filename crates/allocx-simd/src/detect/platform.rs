#[cfg(target_os = "windows")]
mod windows;

#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    not(target_feature = "crt-static"),
    allocx_glibc_2_33
))]
mod glibc;

use core::arch::x86_64::{__cpuid_count, _xgetbv};

use crate::{
    BuildOnlyReason, InitSource,
    detect::publication::{Cache, Grant, Sealed},
    engine::Profile,
};

#[cfg(all(target_os = "linux", target_env = "musl"))]
use core::arch::asm;

pub(crate) struct Provider;

impl Provider {
    pub(crate) const GLIBC_AVAILABLE: bool = cfg!(all(
        target_os = "linux",
        target_env = "gnu",
        not(target_feature = "crt-static"),
        allocx_glibc_2_33
    ));

    pub(crate) fn automatic() -> Sealed {
        cfg_select! {
            target_os = "windows" => {
                windows::Windows::profile().map_or(
                    Sealed::BuildOnly(BuildOnlyReason::MissingPlatformEvidence),
                    |profile| Sealed::Ready(Grant { profile, source: InitSource::Windows }),
                )
            }
            _ => {
                // The GNU loader's local snapshot cannot authorize all CPUs
                // or future affinity changes. musl has no equivalent provider.
                Sealed::BuildOnly(BuildOnlyReason::NoProcessGuarantee)
            }
        }
    }

    pub(crate) unsafe fn qualified(source: InitSource) -> Sealed {
        let profile = match source {
            // SAFETY: The host contract covers the current detector and
            // all future users. musl additionally gates the current thread.
            InitSource::LocalCpuid => unsafe { Self::local() },
            InitSource::MuslCpuid => return unsafe { Self::musl() },
            InitSource::GlibcSnapshot => {
                cfg_select! {
                    all(
                        target_os = "linux",
                        target_env = "gnu",
                        not(target_feature = "crt-static"),
                        allocx_glibc_2_33
                    ) => {
                        // SAFETY: The host commits to an initialized, authentic
                        // glibc runtime and its CPU range for this plan.
                        unsafe { glibc::Glibc::profile() }
                    }
                    _ => {
                        return Sealed::BuildOnly(BuildOnlyReason::NotCompiled);
                    }
                }
            }
            InitSource::Windows => return Sealed::Failed,
        };
        profile.map_or(Sealed::Failed, |profile| {
            Sealed::Ready(Grant { profile, source })
        })
    }

    // Keep CPUID out of the guarded caller even with LTO.
    #[inline(never)]
    unsafe fn local() -> Option<Profile> {
        let max = __cpuid_count(0, 0).eax;
        Cache::classify(
            max,
            || {
                let leaf = __cpuid_count(1, 0);
                (leaf.ecx, leaf.edx)
            },
            || __cpuid_count(7, 0).ebx,
            || {
                // SAFETY: classify checked XSAVE, OSXSAVE and AVX before
                // calling this closure; XCR0 is the defined index zero.
                unsafe { _xgetbv(0) }
            },
        )
    }

    #[cfg(all(target_os = "linux", target_env = "musl"))]
    #[cold]
    unsafe fn musl() -> Sealed {
        const SYS_ARCH_PRCTL: isize = 158;
        const ARCH_GET_CPUID: usize = 0x1011;
        let result: isize;
        // SAFETY: This is x86_64 Linux LP64. The host established that the
        // syscall is permitted, returns faithfully and will not trap or kill.
        // No libc wrapper or TLS errno is used. This operation takes no pointer.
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
        Self::after_get(result, || {
            // SAFETY: after_get calls us only after exactly 1. The host
            // ensures no permission revocation during the probe.
            unsafe { Self::local() }
        })
    }

    #[cfg(not(all(target_os = "linux", target_env = "musl")))]
    unsafe fn musl() -> Sealed {
        Sealed::BuildOnly(BuildOnlyReason::NotCompiled)
    }

    #[cfg(any(test, all(target_os = "linux", target_env = "musl")))]
    fn after_get(result: isize, read: impl FnOnce() -> Option<Profile>) -> Sealed {
        if result != 1 {
            return Sealed::BuildOnly(BuildOnlyReason::HostProbeRejected);
        }
        read().map_or(Sealed::Failed, |profile| {
            Sealed::Ready(Grant {
                profile,
                source: InitSource::MuslCpuid,
            })
        })
    }
}

#[test]
fn only_exactly_one_allows_the_cpuid_callback() {
    for result in [isize::MIN, -38, -22, -13, -4, -1, 0, 2, isize::MAX] {
        assert_eq!(
            Provider::after_get(result, || panic!("CPUID not authorized")),
            Sealed::BuildOnly(BuildOnlyReason::HostProbeRejected)
        );
    }
    assert_eq!(
        Provider::after_get(1, || Some(Profile::Avx2)),
        Sealed::Ready(Grant {
            profile: Profile::Avx2,
            source: InitSource::MuslCpuid,
        })
    );
}
