// These are private whole-slice leaves. Every hardware function requires
// its target features for the entire call. No vector crosses the dispatch ABI.
#[cfg(target_arch = "x86")]
use core::arch::x86::{
    _mm_cmpeq_epi8, _mm_cmpeq_epi32, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8,
    _mm_set1_epi32, _mm_storeu_si128, _mm_xor_si128,
};

#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::{
    _mm_cmpeq_epi8, _mm_cmpeq_epi32, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8,
    _mm_set1_epi32, _mm_storeu_si128, _mm_xor_si128, _mm256_cmpeq_epi8, _mm256_cmpeq_epi32,
    _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_set1_epi8, _mm256_set1_epi32,
    _mm256_storeu_si256, _mm256_xor_si256, _mm512_cmpeq_epi8_mask, _mm512_cmpeq_epi32_mask,
    _mm512_loadu_si512, _mm512_set1_epi8, _mm512_set1_epi32,
};

pub(crate) struct Sse2;

#[cfg(target_arch = "x86_64")]
pub(crate) struct Avx2;

#[cfg(target_arch = "x86_64")]
pub(crate) struct Avx512;

#[cfg(target_feature = "sse2")]
impl Sse2 {
    #[inline]
    pub(crate) fn match3(bytes: &[u8; 16], needles: [u8; 3]) -> [u16; 3] {
        // SAFETY: The compilation target includes SSE2 and the array is
        // exactly one unaligned load, even if the next page is inaccessible.
        unsafe {
            let data = _mm_loadu_si128(bytes.as_ptr().cast());
            needles.map(|v| _mm_movemask_epi8(_mm_cmpeq_epi8(data, _mm_set1_epi8(v as i8))) as u16)
        }
    }
}

macro_rules! integer_kernels {
    ($isa:ident, $feature:literal, $bytes:literal, $words:literal, $all:expr,
     $load:ident,$store:ident,$mask:ident,$splat:ident,$word:ident,$eq:ident,$eq32:ident,$xor:ident) => {
        impl $isa {
            #[target_feature(enable=$feature)]
            pub(crate) unsafe fn find(bytes: &[u8], needle: u8) -> Option<usize> {
                let (blocks, tail) = bytes.as_chunks::<$bytes>();
                let key = $splat(needle as i8);
                for (i, block) in blocks.iter().enumerate() {
                    // SAFETY: Every block is a complete unaligned vector.
                    let v = unsafe { $load(block.as_ptr().cast()) };
                    let bits = $mask($eq(v, key)) as u32;
                    if bits != 0 {
                        return Some(i * $bytes + bits.trailing_zeros() as usize);
                    }
                }
                tail.iter()
                    .position(|v| *v == needle)
                    .map(|i| blocks.len() * $bytes + i)
            }

            #[target_feature(enable=$feature)]
            pub(crate) unsafe fn count(bytes: &[u8], needle: u8) -> usize {
                let (blocks, tail) = bytes.as_chunks::<$bytes>();
                let key = $splat(needle as i8);
                let mut n = 0;
                for block in blocks {
                    // SAFETY: Every block is a complete unaligned vector.
                    let v = unsafe { $load(block.as_ptr().cast()) };
                    n += ($mask($eq(v, key)) as u32).count_ones() as usize;
                }
                n + tail.iter().filter(|v| **v == needle).count()
            }

            #[target_feature(enable=$feature)]
            pub(crate) unsafe fn equal(a: &[u8], b: &[u8]) -> bool {
                let (aa, ta) = a.as_chunks::<$bytes>();
                let (bb, tb) = b.as_chunks::<$bytes>();
                for (left, right) in aa.iter().zip(bb) {
                    // SAFETY: Both unaligned inputs are complete, read-only arrays.
                    let bits = unsafe {
                        $mask($eq(
                            $load(left.as_ptr().cast()),
                            $load(right.as_ptr().cast()),
                        )) as u32
                    };
                    if bits != $all {
                        return false;
                    }
                }
                ta == tb
            }

            #[target_feature(enable=$feature)]
            pub(crate) unsafe fn words(data: &[u32], needle: u32) -> Option<usize> {
                let (blocks, tail) = data.as_chunks::<$words>();
                let key = $word(needle as i32);
                for (i, block) in blocks.iter().enumerate() {
                    // SAFETY: Four bytes per element; loadu needs no extra alignment.
                    let v = unsafe { $load(block.as_ptr().cast()) };
                    let bits = $mask($eq32(v, key)) as u32;
                    if bits != 0 {
                        // Each matching dword contributes exactly four adjacent bits.
                        return Some(i * $words + bits.trailing_zeros() as usize / 4);
                    }
                }
                tail.iter()
                    .position(|v| *v == needle)
                    .map(|i| blocks.len() * $words + i)
            }

            #[target_feature(enable=$feature)]
            pub(crate) unsafe fn xor(dst: &mut [u8], src: &[u8]) {
                let (out, to) = dst.as_chunks_mut::<$bytes>();
                let (input, ti) = src.as_chunks::<$bytes>();
                for (d, s) in out.iter_mut().zip(input) {
                    // SAFETY: Exclusive contiguous destination and disjoint source.
                    // Derive the pointer once for both load and store.
                    let p = d.as_mut_ptr().cast();
                    unsafe { $store(p, $xor($load(p), $load(s.as_ptr().cast()))) };
                }
                for (d, s) in to.iter_mut().zip(ti) {
                    *d ^= *s;
                }
            }
        }
    };
}

integer_kernels!(
    Sse2,
    "sse2",
    16,
    4,
    0xffff,
    _mm_loadu_si128,
    _mm_storeu_si128,
    _mm_movemask_epi8,
    _mm_set1_epi8,
    _mm_set1_epi32,
    _mm_cmpeq_epi8,
    _mm_cmpeq_epi32,
    _mm_xor_si128
);

#[cfg(target_arch = "x86_64")]
integer_kernels!(
    Avx2,
    "avx2",
    32,
    8,
    u32::MAX,
    _mm256_loadu_si256,
    _mm256_storeu_si256,
    _mm256_movemask_epi8,
    _mm256_set1_epi8,
    _mm256_set1_epi32,
    _mm256_cmpeq_epi8,
    _mm256_cmpeq_epi32,
    _mm256_xor_si256
);

#[cfg(target_arch = "x86_64")]
impl Avx512 {
    #[target_feature(enable = "avx512f")]
    pub(crate) unsafe fn words(data: &[u32], needle: u32) -> Option<usize> {
        let (blocks, tail) = data.as_chunks::<16>();
        let key = _mm512_set1_epi32(needle as i32);
        for (i, block) in blocks.iter().enumerate() {
            // SAFETY: Exactly 16 dwords. This path needs F but not BW.
            let bits =
                unsafe { _mm512_cmpeq_epi32_mask(_mm512_loadu_si512(block.as_ptr().cast()), key) };
            if bits != 0 {
                return Some(i * 16 + bits.trailing_zeros() as usize);
            }
        }
        tail.iter()
            .position(|v| *v == needle)
            .map(|i| blocks.len() * 16 + i)
    }

    #[target_feature(enable = "avx512f,avx512bw")]
    pub(crate) unsafe fn find(bytes: &[u8], needle: u8) -> Option<usize> {
        let (blocks, tail) = bytes.as_chunks::<64>();
        let key = _mm512_set1_epi8(needle as i8);
        for (i, block) in blocks.iter().enumerate() {
            // SAFETY: The unaligned read covers exactly one complete block.
            let bits =
                unsafe { _mm512_cmpeq_epi8_mask(_mm512_loadu_si512(block.as_ptr().cast()), key) };
            if bits != 0 {
                return Some(i * 64 + bits.trailing_zeros() as usize);
            }
        }
        tail.iter()
            .position(|v| *v == needle)
            .map(|i| blocks.len() * 64 + i)
    }

    #[target_feature(enable = "avx512f,avx512bw")]
    pub(crate) unsafe fn count(bytes: &[u8], needle: u8) -> usize {
        let (blocks, tail) = bytes.as_chunks::<64>();
        let key = _mm512_set1_epi8(needle as i8);
        let mut n = 0;
        for block in blocks {
            // SAFETY: As in find; no masked partial read.
            let bits =
                unsafe { _mm512_cmpeq_epi8_mask(_mm512_loadu_si512(block.as_ptr().cast()), key) };
            n += bits.count_ones() as usize;
        }
        n + tail.iter().filter(|v| **v == needle).count()
    }

    #[target_feature(enable = "avx512f,avx512bw")]
    pub(crate) unsafe fn equal(a: &[u8], b: &[u8]) -> bool {
        let (aa, ta) = a.as_chunks::<64>();
        let (bb, tb) = b.as_chunks::<64>();
        for (left, right) in aa.iter().zip(bb) {
            // SAFETY: Each input contains 64 initialized bytes.
            let bits = unsafe {
                _mm512_cmpeq_epi8_mask(
                    _mm512_loadu_si512(left.as_ptr().cast()),
                    _mm512_loadu_si512(right.as_ptr().cast()),
                )
            };
            if bits != u64::MAX {
                return false;
            }
        }
        ta == tb
    }
}
