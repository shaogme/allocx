#[cfg(any(test, target_os = "windows"))]
mod windows;

#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    not(target_feature = "crt-static"),
    allocx_glibc_2_33
))]
mod glibc;

#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    not(target_feature = "crt-static"),
    allocx_glibc_2_33
))]
use allocx_sys::cpu::Glibc;

use crate::{
    BuildOnlyReason, InitSource,
    detect::publication::{Cache, Grant, Sealed},
};
use allocx_sys::cpu::Local;

#[cfg(test)]
use crate::engine::Profile;

pub(crate) struct Provider;

impl Provider {
    pub(crate) const fn glibc_available() -> bool {
        cfg_select! {
            all(target_os = "linux", target_env = "gnu", not(target_feature = "crt-static"), allocx_glibc_2_33) => {
                Glibc::available()
            }
            _ => { false }
        }
    }

    pub(crate) fn automatic() -> Sealed {
        cfg_select! {
            target_os = "windows" => {
                windows::Windows::profile().map_or(
                    Sealed::BuildOnly(BuildOnlyReason::MissingPlatformEvidence),
                    |profile| Sealed::Ready(Grant::base(InitSource::Windows, profile)),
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
        match source {
            // SAFETY: The host contract covers the current detector and
            // all future users. musl additionally gates the current thread.
            #[cfg(not(all(target_os = "linux", target_env = "musl")))]
            InitSource::LocalCpuid => {
                unsafe { Self::local(InitSource::LocalCpuid) }.map_or(Sealed::Failed, Sealed::Ready)
            }
            #[cfg(all(target_os = "linux", target_env = "musl"))]
            InitSource::LocalCpuid => Sealed::BuildOnly(BuildOnlyReason::HostProbeRejected),
            InitSource::MuslCpuid => unsafe { Self::musl() },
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
                        unsafe { glibc::Glibc::grant() }.map_or(Sealed::Failed, Sealed::Ready)
                    }
                    _ => {
                        Sealed::BuildOnly(BuildOnlyReason::NotCompiled)
                    }
                }
            }
            InitSource::Windows => Sealed::Failed,
        }
    }

    // Keep CPUID out of the guarded caller even with LTO.
    #[inline(never)]
    unsafe fn local(source: InitSource) -> Option<Grant> {
        // SAFETY: Host authorization covers this thread throughout the probe.
        let max = unsafe { Local::max_leaf() };
        Cache::classify(
            source,
            max,
            // SAFETY: classify checks the maximum leaf and the host permits CPUID.
            || unsafe { Local::signature() },
            || unsafe { Local::extended() },
            // SAFETY: classify checks XSAVE, OSXSAVE and AVX before calling.
            || unsafe { Local::xcr0() },
        )
    }

    #[cfg(all(target_os = "linux", target_env = "musl"))]
    #[cold]
    unsafe fn musl() -> Sealed {
        // SAFETY: The explicit host contract permits a faithful returning syscall.
        let result = unsafe { Local::cpuid_permission() };
        Self::after_get(result, || {
            // SAFETY: after_get calls us only after exactly 1. The host
            // ensures no permission revocation during the probe.
            unsafe { Self::local(InitSource::MuslCpuid) }
        })
    }

    #[cfg(not(all(target_os = "linux", target_env = "musl")))]
    unsafe fn musl() -> Sealed {
        Sealed::BuildOnly(BuildOnlyReason::NotCompiled)
    }

    #[cfg(any(test, all(target_os = "linux", target_env = "musl")))]
    fn after_get(result: isize, read: impl FnOnce() -> Option<Grant>) -> Sealed {
        if result != 1 {
            return Sealed::BuildOnly(BuildOnlyReason::HostProbeRejected);
        }
        read().map_or(Sealed::Failed, Sealed::Ready)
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
        Provider::after_get(1, || Some(Grant::base(
            InitSource::MuslCpuid,
            Profile::Avx2
        ))),
        Sealed::Ready(Grant::base(InitSource::MuslCpuid, Profile::Avx2))
    );
}
