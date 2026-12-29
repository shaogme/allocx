//! XXH3-64 striped integer accumulators for x86_64. The wire result is
//! identical to the portable path. See xxHash v0.8.3 (BSD-2-Clause).
use core::{
    arch::x86_64::{
        __m128i, __m256i, __m512i, _mm_add_epi64, _mm_mul_epu32, _mm_set1_epi64x,
        _mm_shuffle_epi32, _mm_slli_epi64, _mm_srli_epi64, _mm_xor_si128, _mm256_add_epi64,
        _mm256_mul_epu32, _mm256_set1_epi64x, _mm256_shuffle_epi32, _mm256_slli_epi64,
        _mm256_srli_epi64, _mm256_xor_si256, _mm512_add_epi64, _mm512_mul_epu32, _mm512_set1_epi64,
        _mm512_shuffle_epi32, _mm512_slli_epi64, _mm512_srli_epi64, _mm512_xor_si512,
    },
    mem::transmute,
};

use super::portable::{Codec, Secret};

// One macro keeps the lane arithmetic identical across register widths.
// Data and secret are always 64-byte slices (even for a partial block's
// final overlapping stripe); no padding, callback, or aligned load assumed.
macro_rules! kernel {
    ($name:ident, $isa:literal, $v:ty, $bytes:literal, $broadcast:ident, $sum:ident,
     $xor:ident, $mul:ident, $shr:ident, $shl:ident, $shuffle:ident) => {
        #[target_feature(enable = $isa)]
        pub(super) unsafe fn $name(input: &[u8], key: &Secret) -> u64 {
            // SAFETY: Both arrays are 64 bytes, and every integer bit pattern
            // is a valid vector of integer lanes. x86_64 is little endian.
            let mut acc = unsafe { transmute::<[u64; 8], [$v; 64 / $bytes]>(Codec::initial()) };
            Codec::traverse(
                input,
                key,
                &mut acc,
                |words, data, mask| {
                    for (i, a) in words.iter_mut().enumerate() {
                        // SAFETY: exactly 64 / width groups; data and mask both
                        // have 64 initialized bytes. read_unaligned needs no padding.
                        let (d, k) = unsafe {
                            (
                                data.as_ptr().add(i * $bytes).cast::<$v>().read_unaligned(),
                                mask.as_ptr().add(i * $bytes).cast::<$v>().read_unaligned(),
                            )
                        };
                        let mixed = $xor(d, k);
                        let product = $mul(mixed, $shr::<32>(mixed));
                        // Rotate the two 64-bit lanes of each 128-bit pair.
                        *a = $sum(*a, $sum(product, $shuffle::<0x4e>(d)));
                    }
                },
                |words, mask| {
                    let prime = $broadcast(Codec::p32() as i64);
                    for (i, a) in words.iter_mut().enumerate() {
                        // SAFETY: i indexes a full width of this 64-byte secret stripe.
                        let k =
                            unsafe { mask.as_ptr().add(i * $bytes).cast::<$v>().read_unaligned() };
                        let x = $xor($xor(*a, $shr::<47>(*a)), k);
                        // Multiply by a 32-bit prime modulo 2^64: two unsigned
                        // low-word products, no AVX512DQ 64x64 operation.
                        *a = $sum($mul(x, prime), $shl::<32>($mul($shr::<32>(x), prime)));
                    }
                },
            );
            // SAFETY: Inverse of the integer bit reinterpretation above.
            let words = unsafe { transmute::<[$v; 64 / $bytes], [u64; 8]>(acc) };
            Codec::merge(&words, input.len(), key)
        }
    };
}

kernel!(
    sse2,
    "sse2",
    __m128i,
    16,
    _mm_set1_epi64x,
    _mm_add_epi64,
    _mm_xor_si128,
    _mm_mul_epu32,
    _mm_srli_epi64,
    _mm_slli_epi64,
    _mm_shuffle_epi32
);
kernel!(
    avx2,
    "avx2",
    __m256i,
    32,
    _mm256_set1_epi64x,
    _mm256_add_epi64,
    _mm256_xor_si256,
    _mm256_mul_epu32,
    _mm256_srli_epi64,
    _mm256_slli_epi64,
    _mm256_shuffle_epi32
);
kernel!(
    avx512f,
    "avx512f",
    __m512i,
    64,
    _mm512_set1_epi64,
    _mm512_add_epi64,
    _mm512_xor_si512,
    _mm512_mul_epu32,
    _mm512_srli_epi64,
    _mm512_slli_epi64,
    _mm512_shuffle_epi32
);
