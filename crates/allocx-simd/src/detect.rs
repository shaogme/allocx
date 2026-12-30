//! Single publication for an already qualified static plan, never a probe
//! on a reader or a dependency constructor.

#[cfg(all(
    feature = "runtime-dispatch",
    not(miri),
    target_arch = "x86_64",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    target_has_atomic = "32",
    any(
        all(
            target_os = "linux",
            target_vendor = "unknown",
            any(target_env = "gnu", target_env = "musl")
        ),
        all(
            target_os = "windows",
            target_vendor = "pc",
            any(target_env = "msvc", target_env = "gnu")
        )
    )
))]
mod platform;

#[cfg(any(
    all(test, target_has_atomic = "32"),
    all(
        feature = "runtime-dispatch",
        not(miri),
        target_arch = "x86_64",
        target_pointer_width = "64",
        target_endian = "little",
        target_abi = "",
        target_has_atomic = "32",
        any(
            all(
                target_os = "linux",
                target_vendor = "unknown",
                any(target_env = "gnu", target_env = "musl")
            ),
            all(
                target_os = "windows",
                target_vendor = "pc",
                any(target_env = "msvc", target_env = "gnu")
            )
        )
    )
))]
mod publication;

use crate::{
    Capabilities,
    engine::{Engine, Profile},
};

#[cfg(all(
    feature = "runtime-dispatch",
    not(miri),
    target_arch = "x86_64",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    target_has_atomic = "32",
    any(
        all(
            target_os = "linux",
            target_vendor = "unknown",
            any(target_env = "gnu", target_env = "musl")
        ),
        all(
            target_os = "windows",
            target_vendor = "pc",
            any(target_env = "msvc", target_env = "gnu")
        )
    )
))]
use publication::{Cache, Sealed, State};

/// A source of long-lived execution qualification, not a speed ranking.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum InitSource {
    /// Native Win32 capabilities and enabled register state.
    Windows,
    /// CPUID and OS state under an explicit host contract.
    LocalCpuid,
    /// Linux musl host contract plus an affirmative current-thread CPUID query.
    MuslCpuid,
    /// Public GNU libc loader snapshot under an explicit host contract.
    GlibcSnapshot,
}

/// Source selected by an explicitly qualified host. There is no raw-bit
/// or function-pointer entry point.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum HostProbe {
    /// With Linux musl, query ARCH_GET_CPUID before executing CPUID.
    LocalCpuid,
    /// Requires the dedicated dynamic glibc 2.33+ build configuration.
    GlibcSnapshot,
}

/// Why initialization left the build-time ISA floor unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum BuildOnlyReason {
    /// The runtime publication mechanism is not compiled for this target.
    NotCompiled,
    /// No process-wide dynamic execution guarantee is available.
    NoProcessGuarantee,
    /// An OS ABI, capability or prerequisite register state was absent.
    MissingPlatformEvidence,
    /// The controlled host probe did not receive permission to read CPUID.
    HostProbeRejected,
}

/// Read-only view of the process publication state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum InitStatus {
    /// No initializer has claimed the cache.
    Cold,
    /// A publisher is in progress, or was not inherited by a forked child.
    Busy,
    /// The indicated source provided a sealed qualification.
    Ready(InitSource),
    /// No runtime eligibility was published.
    BuildOnly(BuildOnlyReason),
    /// Detection failed or unwound; the cache will not be retried.
    Failed,
}

/// Result of a safe attempt; baseline fallback is a successful library use,
/// not evidence for any additional ISA.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub enum InitOutcome {
    /// This source provided a usable snapshot.
    Ready {
        /// An immutable engine; inspect or bind individual operations.
        engine: Engine,
        /// Provenance of this publication.
        source: InitSource,
    },
    /// No runtime eligibility.
    BuildOnly {
        /// The build-time engine.
        engine: Engine,
        /// Why no runtime plan was published.
        reason: BuildOnlyReason,
    },
    /// Another initializer owns the publication. Do not wait on it.
    Busy,
    /// Detection failed permanently. Operations can still use the baseline.
    Failed,
}

impl InitOutcome {
    /// Use this snapshot, falling back to the build engine on Busy or Failed.
    pub fn engine(self) -> Engine {
        match self {
            Self::Ready { engine, .. } | Self::BuildOnly { engine, .. } => engine,
            Self::Busy | Self::Failed => Engine::for_build(),
        }
    }
}

/// An explicit host request did not publish a new plan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum InitError {
    /// The requested provider was not compiled; no probe was attempted.
    Unavailable,
    /// Another caller owns the detector. Readers need not wait.
    Busy,
    /// Detection failed or unwound, permanently disabling this probe.
    Failed,
    /// The selected provider ran but could not grant runtime eligibility.
    BuildOnly(BuildOnlyReason),
    /// An earlier attempt sealed the cache. Use the state or current engine.
    AlreadySealed(InitStatus),
}

pub(crate) struct Probe;

cfg_select! {
    all(
        feature = "runtime-dispatch",
        not(miri),
        target_arch = "x86_64",
        target_pointer_width = "64",
        target_endian = "little",
        target_abi = "",
        target_has_atomic = "32",
        any(
            all(target_os = "linux", target_vendor = "unknown", any(target_env = "gnu", target_env = "musl")),
            all(target_os = "windows", target_vendor = "pc", any(target_env = "msvc", target_env = "gnu"))
        )
    ) => {
        static PROCESS: Cache = Cache::new();

        impl Probe {
            pub(crate) fn capabilities() -> Capabilities {
                match PROCESS.state() {
                    State::Sealed(Sealed::Ready(grant)) => grant.capabilities(),
                    _ => Capabilities::for_build(),
                }
            }

            pub(crate) fn observation() -> (InitStatus, Option<Profile>) {
                Self::observe(PROCESS.state())
            }

            fn observe(state: State) -> (InitStatus, Option<Profile>) {
                match state {
                    State::Cold => (InitStatus::Cold, None),
                    State::Busy => (InitStatus::Busy, None),
                    State::Sealed(Sealed::Ready(grant)) => {
                        (InitStatus::Ready(grant.source()), Some(grant.profile()))
                    }
                    State::Sealed(Sealed::BuildOnly(reason)) => (InitStatus::BuildOnly(reason), None),
                    State::Sealed(Sealed::Failed) => (InitStatus::Failed, None),
                }
            }

            #[inline]
            pub(crate) fn cold() -> bool {
                PROCESS.cold()
            }

            #[cold]
            pub(crate) fn initialize_auto() -> (InitStatus, Option<Profile>) {
                let state = if Self::cold() {
                    match PROCESS.publish(platform::Provider::automatic) {
                        Ok(record) => State::Sealed(record),
                        Err(seen) => seen,
                    }
                } else {
                    PROCESS.state()
                };
                Self::observe(state)
            }

            fn busy_or_sealed(state: State) -> InitError {
                match Self::observe(state).0 {
                    InitStatus::Cold => InitError::Unavailable,
                    InitStatus::Busy => InitError::Busy,
                    InitStatus::Failed => InitError::Failed,
                    status => InitError::AlreadySealed(status),
                }
            }

            pub(crate) unsafe fn initialize_host(source: HostProbe) -> Result<Profile, InitError> {
                let state = PROCESS.state();
                if state != State::Cold {
                    return Err(Self::busy_or_sealed(state));
                }
                let source = match source {
                    HostProbe::LocalCpuid if cfg!(all(target_os = "linux", target_env = "musl")) => {
                        InitSource::MuslCpuid
                    }
                    HostProbe::LocalCpuid => InitSource::LocalCpuid,
                    HostProbe::GlibcSnapshot if platform::Provider::glibc_available() => {
                        InitSource::GlibcSnapshot
                    }
                    HostProbe::GlibcSnapshot => return Err(InitError::Unavailable),
                };
                match PROCESS.publish(|| {
                    // SAFETY: The public host initializer requires the source
                    // and its resulting instruction/state scope to be valid.
                    unsafe { platform::Provider::qualified(source) }
                }) {
                    Ok(Sealed::Ready(grant)) => Ok(grant.profile()),
                    Ok(Sealed::BuildOnly(reason)) => Err(InitError::BuildOnly(reason)),
                    Ok(Sealed::Failed) => Err(InitError::Failed),
                    Err(seen) => Err(Self::busy_or_sealed(seen)),
                }
            }
        }
    }
    _ => {
        impl Probe {
            pub(crate) const fn capabilities() -> Capabilities {
                Capabilities::for_build()
            }

            pub(crate) const fn observation() -> (InitStatus, Option<Profile>) {
                (InitStatus::BuildOnly(BuildOnlyReason::NotCompiled), None)
            }

            #[inline]
            pub(crate) const fn cold() -> bool {
                false
            }

            pub(crate) const fn initialize_auto() -> (InitStatus, Option<Profile>) {
                Self::observation()
            }

            pub(crate) const unsafe fn initialize_host(_: HostProbe) -> Result<Profile, InitError> {
                Err(InitError::Unavailable)
            }
        }
    }
}
