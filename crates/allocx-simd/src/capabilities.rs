//! Execution eligibility shared by kernels outside this crate.

use crate::{Policy, detect::Probe};

/// Complete target-feature closure of a Rust leaf, not a CPU ranking.
/// A leaf that needs additional instructions must prove all of its requirements.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
#[repr(u8)]
pub enum KernelClass {
    /// x86 SSE2.
    Sse2 = 1,
    /// x86-64 Rust AVX2, including compiler-implied prerequisites.
    Avx2 = 2,
    /// x86-64 Rust AVX-512F, with enabled opmask and ZMM state.
    Avx512F = 4,
    /// x86-64 Rust AVX-512F with its independent DQ extension.
    Avx512FAndDq = 8,
    /// x86-64 Rust AVX-512F with its independent BW extension.
    Avx512FAndBw = 16,
    /// x86 AES-NI with XMM state and SSE2; does not imply SSSE3 or VAES.
    AesXmm = 32,
    /// Little-endian AArch64 Advanced SIMD.
    Neon = 64,
    /// Little-endian AArch64 Advanced SIMD plus Rust's AES target feature.
    ArmAes = 128,
}

/// Immutable evidence for target-feature leaves. No raw-bit constructor,
/// host identifier, untyped function registration or serialized representation.
/// Read or bind outside a short per-key path. Copying/restricting this value
/// does not change any published state or invalidate an older binding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Capabilities(u8);

impl Capabilities {
    /// Authorize portable kernels only; the compiler may still auto-vectorize.
    pub const fn scalar() -> Self {
        Self(0)
    }

    /// Construct solely from the deployment contract of this compiled crate.
    /// Miri never authorizes hardware-specific leaves.
    pub const fn for_build() -> Self {
        let mut state = Self::scalar();
        if cfg!(miri) {
            return state;
        }
        if cfg!(all(
            any(target_arch = "x86", target_arch = "x86_64"),
            target_feature = "sse2"
        )) {
            state = state.including(KernelClass::Sse2);
            if cfg!(target_feature = "aes") {
                state = state.including(KernelClass::AesXmm);
            }
            // A global feature is a deployment promise, not CPU detection.
            // Keep lower-feature holes (e.g. custom targets/negative flags)
            // from silently promoting an independently compiled leaf.
            if cfg!(all(
                target_arch = "x86_64",
                target_feature = "sse3",
                target_feature = "ssse3",
                target_feature = "sse4.1",
                target_feature = "sse4.2",
                target_feature = "avx",
                target_feature = "avx2"
            )) {
                state = state.including(KernelClass::Avx2);
                if cfg!(all(
                    target_feature = "avx512f",
                    target_feature = "fma",
                    target_feature = "f16c"
                )) {
                    state = state.including(KernelClass::Avx512F);
                    if cfg!(target_feature = "avx512dq") {
                        state = state.including(KernelClass::Avx512FAndDq);
                    }
                    if cfg!(target_feature = "avx512bw") {
                        state = state.including(KernelClass::Avx512FAndBw);
                    }
                }
            }
        }
        if cfg!(all(
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        )) {
            state = state.including(KernelClass::Neon);
            if cfg!(target_feature = "aes") {
                state = state.including(KernelClass::ArmAes);
            }
        }
        state
    }

    /// Read the sealed execution capability snapshot, or the build floor.
    /// Does not probe, allocate, block or wait for an in-flight publisher.
    pub fn current() -> Self {
        Probe::capabilities()
    }

    /// Attempt this linked instance's ordinary safe initialization, then take
    /// a snapshot. On an unsupported platform this just returns the build floor.
    pub fn initialize_auto() -> Self {
        if Probe::cold() {
            Probe::initialize_auto();
        }
        Self::current()
    }

    /// Does this snapshot authorize this entire Rust target-feature class?
    /// This never upgrades Win32 restricted-leaf evidence to a Rust leaf.
    #[inline]
    pub const fn supports(self, class: KernelClass) -> bool {
        self.0 & class as u8 != 0
    }

    /// Return the intersection with this restriction. Does not undo build flags.
    pub const fn restrict(self, policy: Policy) -> Self {
        match policy {
            Policy::ScalarOnly => Self::scalar(),
            Policy::NoAvx512 => Self(
                self.0
                    & !(KernelClass::Avx512F as u8
                        | KernelClass::Avx512FAndBw as u8
                        | KernelClass::Avx512FAndDq as u8),
            ),
        }
    }

    pub(crate) const fn including(self, class: KernelClass) -> Self {
        Self(self.0 | class as u8)
    }
}
