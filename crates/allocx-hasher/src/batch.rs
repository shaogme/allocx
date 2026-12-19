use crate::Fx2Build;

#[cfg(feature = "simd")]
use allocx_simd::Capabilities;

#[cfg(all(feature = "simd", target_arch = "x86_64"))]
use {
    allocx_simd::KernelClass,
    core::arch::x86_64::{
        __m256i, __m512i, _mm256_add_epi64, _mm256_loadu_si256, _mm256_mul_epu32, _mm256_or_si256,
        _mm256_set1_epi64x, _mm256_slli_epi64, _mm256_srli_epi64, _mm256_storeu_si256,
        _mm512_add_epi64, _mm512_loadu_si512, _mm512_mullo_epi64, _mm512_rol_epi64,
        _mm512_set1_epi64, _mm512_storeu_si512,
    },
};

// rustc-hash 2.1.5's 64-bit multiply in the single-u64 path.
const K: u64 = 0xf135_7aea_2e62_a9c5;

/// Independent-key hash batch mismatch. The output is untouched.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BatchError {
    /// Number of input keys.
    pub input: usize,
    /// Number of provided output slots.
    pub output: usize,
}

/// Identity of a particular qualified independent-u64 kernel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fx2Backend {
    /// Portable scalar arithmetic (the compiler may vectorize).
    Scalar,
    /// Four independent 64-bit products per AVX2 vector.
    Avx2,
    /// Eight full 64-bit products; both AVX-512F and DQ are required.
    Avx512FAndDq,
}

/// Pre-bound operation on independent u64 keys, not the hash of their concatenation.
///
/// Each output is what this builder would return for one key independently. A
/// bound kernel cannot change the algorithm, seed, or the order of the outputs.
#[derive(Clone, Copy)]
pub struct Fx2Batch {
    seed: u64,
    backend: Fx2Backend,
    threshold: usize,
}

impl Fx2Batch {
    /// Portable choice until the application supplies its own qualified policy.
    pub const fn new(builder: &Fx2Build) -> Self {
        Self {
            seed: builder.seed(),
            backend: Fx2Backend::Scalar,
            threshold: 0,
        }
    }

    /// The threshold counts independent keys, not bytes. Binding uses at least
    /// one complete vector: four keys for AVX2 or eight keys for F+DQ.
    ///
    /// An unavailable implementation returns `None`, including on platforms
    /// which have only restricted ISA evidence. Eligibility is checked once;
    /// the hot loop reads no publication state.
    #[cfg(feature = "simd")]
    pub fn bind_backend(
        builder: &Fx2Build,
        caps: Capabilities,
        backend: Fx2Backend,
        threshold: usize,
    ) -> Option<Self> {
        #[cfg(not(target_arch = "x86_64"))]
        let _ = caps;
        let minimum = match backend {
            Fx2Backend::Scalar => 0,
            #[cfg(target_arch = "x86_64")]
            Fx2Backend::Avx2 if caps.supports(KernelClass::Avx2) => 4,
            #[cfg(target_arch = "x86_64")]
            Fx2Backend::Avx512FAndDq if caps.supports(KernelClass::Avx512FAndDq) => 8,
            _ => return None,
        };
        Some(Self {
            seed: builder.seed(),
            backend,
            threshold: threshold.max(minimum),
        })
    }

    /// Effective kernel for this many independent keys. Any remainder still uses
    /// the portable expression.
    pub const fn backend_for(&self, keys: usize) -> Fx2Backend {
        if keys < self.threshold {
            Fx2Backend::Scalar
        } else {
            self.backend
        }
    }

    /// Hash independent integer keys in order; on length mismatch writes nothing.
    ///
    /// No allocation or access outside either slice. Requires no alignment beyond
    /// the Rust slices' own element alignment.
    pub fn hash_u64s(&self, input: &[u64], out: &mut [u64]) -> Result<(), BatchError> {
        if input.len() != out.len() {
            return Err(BatchError {
                input: input.len(),
                output: out.len(),
            });
        }
        let (input, out) = match self.backend_for(input.len()) {
            #[cfg(all(feature = "simd", target_arch = "x86_64"))]
            Fx2Backend::Avx2 => {
                let (groups, tail) = input.as_chunks::<4>();
                let (groups_out, tail_out) = out.as_chunks_mut::<4>();
                // SAFETY: Binding proved the complete Rust AVX2 ISA. Safe
                // partitioning provides equal, disjoint full groups and tails.
                unsafe { Self::avx2(self.seed, groups, groups_out) };
                (tail, tail_out)
            }
            #[cfg(all(feature = "simd", target_arch = "x86_64"))]
            Fx2Backend::Avx512FAndDq => {
                let (groups, tail) = input.as_chunks::<8>();
                let (groups_out, tail_out) = out.as_chunks_mut::<8>();
                // SAFETY: Binding proved the Rust AVX-512F and DQ closure.
                // These are disjoint full groups; the remainder is not passed.
                unsafe { Self::avx512(self.seed, groups, groups_out) };
                (tail, tail_out)
            }
            _ => (input, out),
        };
        for (key, result) in input.iter().zip(out) {
            *result = self.seed.wrapping_add(*key).wrapping_mul(K).rotate_left(26);
        }
        Ok(())
    }
}

#[cfg(all(feature = "simd", target_arch = "x86_64"))]
impl Fx2Batch {
    /// Rust AVX2 closure, including enabled XMM/YMM state, must be established by
    /// the caller. The compiler may not inline this leaf into generic code.
    #[target_feature(enable = "avx2")]
    #[inline(never)]
    unsafe fn avx2(seed: u64, src: &[[u64; 4]], dst: &mut [[u64; 4]]) {
        let base = _mm256_set1_epi64x(seed as i64);
        let k = _mm256_set1_epi64x(K as i64);
        let kh = _mm256_srli_epi64::<32>(k);
        for (input, output) in src.iter().zip(dst) {
            // SAFETY: These are complete 32-byte groups split by the safe caller.
            // Unaligned intrinsics do not require vector-aligned addresses.
            unsafe {
                let v =
                    _mm256_add_epi64(_mm256_loadu_si256(input.as_ptr().cast::<__m256i>()), base);
                // Low half of (vh * 2^32 + vl) * (kh * 2^32 + kl):
                // vl*kl + ((vl*kh + vh*kl) << 32), modulo 2^64.
                let lo = _mm256_mul_epu32(v, k);
                let cross = _mm256_add_epi64(
                    _mm256_mul_epu32(v, kh),
                    _mm256_mul_epu32(_mm256_srli_epi64::<32>(v), k),
                );
                let full = _mm256_add_epi64(lo, _mm256_slli_epi64::<32>(cross));
                let rotated =
                    _mm256_or_si256(_mm256_slli_epi64::<26>(full), _mm256_srli_epi64::<38>(full));
                _mm256_storeu_si256(output.as_mut_ptr().cast::<__m256i>(), rotated);
            }
        }
    }

    /// The caller must establish Rust AVX-512F and DQ, including opmask/ZMM state.
    /// AVX-512F or F+BW alone does not authorize the 64-bit product.
    #[target_feature(enable = "avx512f,avx512dq")]
    #[inline(never)]
    unsafe fn avx512(seed: u64, src: &[[u64; 8]], dst: &mut [[u64; 8]]) {
        let base = _mm512_set1_epi64(seed as i64);
        let k = _mm512_set1_epi64(K as i64);
        for (input, output) in src.iter().zip(dst) {
            // SAFETY: Both references span a complete 64-byte group. These
            // intrinsics neither touch a tail nor require vector alignment.
            unsafe {
                let v = _mm512_loadu_si512(input.as_ptr().cast::<__m512i>());
                let rotated =
                    _mm512_rol_epi64::<26>(_mm512_mullo_epi64(_mm512_add_epi64(v, base), k));
                _mm512_storeu_si512(output.as_mut_ptr().cast::<__m512i>(), rotated);
            }
        }
    }
}
