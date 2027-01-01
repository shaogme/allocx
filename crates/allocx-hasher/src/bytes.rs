//! Seeded XXH3-64 from the xxHash 0.8.3 specification. Table key framing is
//! deliberately outside this one-message API. See licenses/xxhash-BSD-2-Clause.txt.
mod portable;
#[cfg(all(feature = "simd", target_arch = "x86_64", not(miri)))]
mod x86;

use self::portable::{Codec, Secret};

#[cfg(feature = "simd")]
use allocx_simd::Capabilities;

#[cfg(all(feature = "simd", target_arch = "x86_64", not(miri)))]
use {allocx_simd::KernelClass, core::num::NonZeroUsize};

/// Implementation of the long-input kernel; never changes the output format.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Xxh3Backend {
    /// Endian-independent Rust, possibly auto-vectorized by the compiler.
    Portable,
    /// Four 128-bit SSE2 groups per stripe.
    Sse2,
    /// Two 256-bit AVX2 groups per stripe.
    Avx2,
    /// One 512-bit AVX-512F group per stripe; no byte/word extension required.
    Avx512F,
}

/// A reusable, allocation-free one-shot XXH3-64 configuration.
/// Short messages use the portable algorithm irrespective of the bound leaves.
/// Nonzero seeds derive a local 192-byte secret only when hashing a long
/// message, never during construction or for a short message. The handle
/// owns neither borrowed inputs nor process-global mutable state.
#[derive(Clone, Copy)]
pub struct Xxh3Bytes {
    seed: u64,
    base: Xxh3Backend,
    #[cfg(all(feature = "simd", target_arch = "x86_64", not(miri)))]
    avx2_at: Option<NonZeroUsize>,
    #[cfg(all(feature = "simd", target_arch = "x86_64", not(miri)))]
    wide_at: Option<NonZeroUsize>,
}

impl Xxh3Bytes {
    /// Construct a portable handle without inspecting process state.
    pub const fn new(seed: u64) -> Self {
        Self {
            seed,
            base: Xxh3Backend::Portable,
            #[cfg(all(feature = "simd", target_arch = "x86_64", not(miri)))]
            avx2_at: None,
            #[cfg(all(feature = "simd", target_arch = "x86_64", not(miri)))]
            wide_at: None,
        }
    }

    /// Bind once. Use the narrow qualified x86 baseline for long messages;
    /// wider automatic thresholds need workload-specific evidence.
    #[cfg(feature = "simd")]
    pub fn bind(seed: u64, caps: Capabilities) -> Self {
        Self::bind_tuned(seed, caps, None, None)
    }

    /// Like [`Self::bind`], but allow explicit, workload-chosen byte thresholds.
    /// Ineligible widths and `None` are skipped. At a length meeting both
    /// thresholds the eligible 512-bit route has priority. No route sees
    /// input shorter than the 241-byte long-algorithm boundary.
    #[cfg(feature = "simd")]
    pub fn bind_tuned(
        seed: u64,
        caps: Capabilities,
        avx2_min_bytes: Option<usize>,
        avx512f_min_bytes: Option<usize>,
    ) -> Self {
        #[cfg(all(target_arch = "x86_64", not(miri)))]
        {
            let at = |len: Option<usize>, class| {
                len.filter(|_| caps.supports(class))
                    .and_then(|n| NonZeroUsize::new(n.max(241)))
            };
            Self {
                seed,
                base: if caps.supports(KernelClass::Sse2) {
                    Xxh3Backend::Sse2
                } else {
                    Xxh3Backend::Portable
                },
                avx2_at: at(avx2_min_bytes, KernelClass::Avx2),
                wide_at: at(avx512f_min_bytes, KernelClass::Avx512F),
            }
        }
        #[cfg(not(all(target_arch = "x86_64", not(miri))))]
        {
            let _ = caps;
            let _ = avx2_min_bytes;
            let _ = avx512f_min_bytes;
            Self::new(seed)
        }
    }

    /// Force one qualified long kernel, or return `None` without running it.
    #[cfg(feature = "simd")]
    pub fn bind_backend(seed: u64, caps: Capabilities, backend: Xxh3Backend) -> Option<Self> {
        let supported = match backend {
            Xxh3Backend::Portable => true,
            #[cfg(all(target_arch = "x86_64", not(miri)))]
            Xxh3Backend::Sse2 => caps.supports(KernelClass::Sse2),
            #[cfg(all(target_arch = "x86_64", not(miri)))]
            Xxh3Backend::Avx2 => caps.supports(KernelClass::Avx2),
            #[cfg(all(target_arch = "x86_64", not(miri)))]
            Xxh3Backend::Avx512F => caps.supports(KernelClass::Avx512F),
            #[cfg(not(all(target_arch = "x86_64", not(miri))))]
            _ => {
                let _ = caps;
                false
            }
        };
        supported.then_some(Self {
            base: backend,
            ..Self::new(seed)
        })
    }

    /// Inspect the selected route without reading the process cache.
    pub fn backend_for(&self, len: usize) -> Xxh3Backend {
        if len <= 240 {
            return Xxh3Backend::Portable;
        }
        #[cfg(all(feature = "simd", target_arch = "x86_64", not(miri)))]
        {
            if self.wide_at.is_some_and(|n| len >= n.get()) {
                return Xxh3Backend::Avx512F;
            }
            if self.avx2_at.is_some_and(|n| len >= n.get()) {
                return Xxh3Backend::Avx2;
            }
        }
        self.base
    }

    /// Return `XXH3_64bits_withSeed(bytes, seed)`. Only the logical input
    /// slice is readable. This is a noncryptographic comparison checksum.
    pub fn hash_bytes(&self, bytes: &[u8]) -> u64 {
        if bytes.len() <= 240 {
            return Codec::short(bytes, self.seed);
        }
        // All long branches use exactly the same secret bytes.
        let derived;
        let secret = if self.seed == 0 {
            Secret::embedded()
        } else {
            derived = Secret::derive(self.seed);
            &derived
        };
        match self.backend_for(bytes.len()) {
            #[cfg(all(feature = "simd", target_arch = "x86_64", not(miri)))]
            Xxh3Backend::Sse2 => {
                // SAFETY: All constructors producing this route require its full Rust execution class.
                unsafe { x86::sse2(bytes, secret) }
            }
            #[cfg(all(feature = "simd", target_arch = "x86_64", not(miri)))]
            Xxh3Backend::Avx2 => {
                // SAFETY: The private base or threshold was bound with an AVX2 qualification.
                unsafe { x86::avx2(bytes, secret) }
            }
            #[cfg(all(feature = "simd", target_arch = "x86_64", not(miri)))]
            Xxh3Backend::Avx512F => {
                // SAFETY: The private base or threshold was bound with an AVX-512F qualification.
                unsafe { x86::avx512f(bytes, secret) }
            }
            _ => Codec::long(bytes, secret),
        }
    }
}
