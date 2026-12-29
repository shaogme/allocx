// These are private whole-slice leaves. Every hardware function requires
// its target features for the entire call. No vector crosses the dispatch ABI.
#[cfg(target_arch = "x86")]
use core::arch::x86::{
    _mm_and_si128, _mm_castsi128_ps, _mm_cmpeq_epi8, _mm_cmpeq_epi32, _mm_loadu_si128,
    _mm_movemask_epi8, _mm_movemask_ps, _mm_or_si128, _mm_sad_epu8, _mm_set1_epi8, _mm_set1_epi32,
    _mm_setzero_si128, _mm_storeu_si128, _mm_sub_epi8, _mm_xor_si128,
};

#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::{
    _mm_and_si128, _mm_castsi128_ps, _mm_cmpeq_epi8, _mm_cmpeq_epi32, _mm_loadu_si128,
    _mm_movemask_epi8, _mm_movemask_ps, _mm_or_si128, _mm_sad_epu8, _mm_set1_epi8, _mm_set1_epi32,
    _mm_setzero_si128, _mm_storeu_si128, _mm_sub_epi8, _mm_xor_si128, _mm256_and_si256,
    _mm256_castsi256_ps, _mm256_cmpeq_epi8, _mm256_cmpeq_epi32, _mm256_loadu_si256,
    _mm256_movemask_epi8, _mm256_movemask_ps, _mm256_or_si256, _mm256_sad_epu8, _mm256_set1_epi8,
    _mm256_set1_epi32, _mm256_setzero_si256, _mm256_storeu_si256, _mm256_sub_epi8,
    _mm256_xor_si256, _mm512_cmpeq_epi8_mask, _mm512_cmpeq_epi32_mask, _mm512_loadu_si512,
    _mm512_set1_epi8, _mm512_set1_epi32, _mm512_storeu_si512, _mm512_xor_si512,
};

#[cfg(target_feature = "sse2")]
use crate::engine::Backend;

pub(crate) struct Sse2;

#[cfg(target_arch = "x86_64")]
pub(crate) struct Avx2;

#[cfg(target_arch = "x86_64")]
pub(crate) struct Avx512;

#[cfg(target_feature = "sse2")]
impl Sse2 {
    pub(crate) const fn backend() -> Backend {
        Backend::Sse2
    }

    #[inline]
    pub(crate) fn masks<const N: usize>(bytes: &[u8; 16], needles: [u8; N]) -> [u16; N] {
        // SAFETY: The compilation target includes SSE2 and the array is
        // exactly one unaligned load, even if the next page is inaccessible.
        unsafe {
            let data = _mm_loadu_si128(bytes.as_ptr().cast());
            needles.map(|v| _mm_movemask_epi8(_mm_cmpeq_epi8(data, _mm_set1_epi8(v as i8))) as u16)
        }
    }
}

// Check the first block before issuing more loads. An OR is only a
// rejection test: a high lane of block i precedes lane zero of i+1.
macro_rules! search_blocks {
    ($blocks:ident, $width:literal, $trial:expr, $compare:expr, $combine:expr, $position:expr) => {{
        let compare = $compare;
        let combine = $combine;
        let position = $position;
        let mut rest = $blocks;
        if $trial && let Some((first, after)) = rest.split_first() {
            if let Some(lane) = position(compare(first)) {
                return Some(lane);
            }
            let (batches, last) = after.as_chunks::<4>();
            for (i, [a, b, c, d]) in batches.iter().enumerate() {
                let lanes = [compare(a), compare(b), compare(c), compare(d)];
                let any = combine(combine(lanes[0], lanes[1]), combine(lanes[2], lanes[3]));
                if position(any).is_some() {
                    for (j, candidates) in lanes.into_iter().enumerate() {
                        if let Some(lane) = position(candidates) {
                            return Some((1 + i * 4 + j) * $width + lane);
                        }
                    }
                }
            }
            rest = last;
        }
        let prefix = $blocks.len() - rest.len();
        for (i, block) in rest.iter().enumerate() {
            if let Some(lane) = position(compare(block)) {
                return Some((prefix + i) * $width + lane);
            }
        }
    }};
}

// Load two independent pairs before either store. Use each destination
// pointer for both its read and write and never overlap a partial tail.
macro_rules! xor_blocks {
    ($dst:ident, $src:ident, $width:literal, $trial:expr, $load:ident, $store:ident, $xor:ident) => {{
        let (out, to) = $dst.as_chunks_mut::<$width>();
        let (input, ti) = $src.as_chunks::<$width>();
        let (mut out, mut input) = (out, input);
        if $trial {
            let (pairs, last) = out.as_chunks_mut::<2>();
            let (rhs, rest) = input.as_chunks::<2>();
            for ([a, b], [x, y]) in pairs.iter_mut().zip(rhs) {
                let pa = a.as_mut_ptr().cast();
                let pb = b.as_mut_ptr().cast();
                // SAFETY: Four complete arrays with two disjoint destinations.
                unsafe {
                    let first = $xor($load(pa), $load(x.as_ptr().cast()));
                    let second = $xor($load(pb), $load(y.as_ptr().cast()));
                    $store(pa, first);
                    $store(pb, second);
                }
            }
            out = last;
            input = rest;
        }
        for (d, s) in out.iter_mut().zip(input) {
            let p = d.as_mut_ptr().cast();
            // SAFETY: Complete exclusive destination and initialized source.
            unsafe { $store(p, $xor($load(p), $load(s.as_ptr().cast()))) };
        }
        for (d, s) in to.iter_mut().zip(ti) {
            *d ^= *s;
        }
    }};
}

macro_rules! integer_kernels {
    ($isa:ident, $feature:literal, $bytes:literal, $words:literal, $all:expr,
     $load:ident,$store:ident,$mask:ident,$splat:ident,$word:ident,$eq:ident,$eq32:ident,
     $xor:ident, $or:ident, $and:ident, $zero:ident, $sub:ident, $sad:ident, $cast:ident, $dword:ident) => {
        impl $isa {
            #[target_feature(enable=$feature)]
            pub(crate) unsafe fn find<const TRIAL: bool>(
                bytes: &[u8],
                needle: u8,
            ) -> Option<usize> {
                let (blocks, tail) = bytes.as_chunks::<$bytes>();
                let key = $splat(needle as i8);
                search_blocks!(
                    blocks,
                    $bytes,
                    TRIAL,
                    |block: &[u8; $bytes]| {
                        // SAFETY: Exactly one initialized vector.
                        $eq(unsafe { $load(block.as_ptr().cast()) }, key)
                    },
                    |a, b| $or(a, b),
                    |v| {
                        let bits = $mask(v) as u32;
                        (bits != 0).then(|| bits.trailing_zeros() as usize)
                    }
                );
                tail.iter()
                    .position(|v| *v == needle)
                    .map(|i| blocks.len() * $bytes + i)
            }

            #[target_feature(enable=$feature)]
            pub(crate) unsafe fn count<const TRIAL: bool>(bytes: &[u8], needle: u8) -> usize {
                let (mut blocks, tail) = bytes.as_chunks::<$bytes>();
                let key = $splat(needle as i8);
                let mut n = 0;
                if TRIAL && blocks.len() >= 4 {
                    let (batches, rest) = blocks.as_chunks::<4>();
                    for window in batches.chunks(255) {
                        let mut sums = [$zero(); 4];
                        for batch in window {
                            for (sum, block) in sums.iter_mut().zip(batch) {
                                // SAFETY: Only complete arrays; each true byte
                                // is -1. Each accumulator has at most 255 steps.
                                let v = unsafe { $load(block.as_ptr().cast()) };
                                *sum = $sub(*sum, $eq(v, key));
                            }
                        }
                        for sum in sums {
                            // Widen each stream independently before combining.
                            let mut partial = [0u64; $bytes / 8];
                            // SAFETY: partial is exactly one vector wide.
                            unsafe { $store(partial.as_mut_ptr().cast(), $sad(sum, $zero())) };
                            n += partial.into_iter().sum::<u64>() as usize;
                        }
                    }
                    blocks = rest;
                }
                for block in blocks {
                    // SAFETY: Every block is a complete unaligned vector.
                    let v = unsafe { $load(block.as_ptr().cast()) };
                    n += ($mask($eq(v, key)) as u32).count_ones() as usize;
                }
                n + tail.iter().filter(|v| **v == needle).count()
            }

            #[target_feature(enable=$feature)]
            pub(crate) unsafe fn equal<const TRIAL: bool>(a: &[u8], b: &[u8]) -> bool {
                let (aa, ta) = a.as_chunks::<$bytes>();
                let (bb, tb) = b.as_chunks::<$bytes>();
                let compare = |left: &[u8; $bytes], right: &[u8; $bytes]| {
                    // SAFETY: Both unaligned inputs are complete, read-only arrays.
                    unsafe { $eq($load(left.as_ptr().cast()), $load(right.as_ptr().cast())) }
                };
                let mut pairs = aa.iter().zip(bb);
                if TRIAL {
                    if let Some((l, r)) = pairs.next()
                        && $mask(compare(l, r)) as u32 != $all
                    {
                        return false;
                    }
                    while pairs.len() >= 2 {
                        let (a, b) = pairs.next().expect("complete pair");
                        let (c, d) = pairs.next().expect("complete pair");
                        if $mask($and(compare(a, b), compare(c, d))) as u32 != $all {
                            return false;
                        }
                    }
                }
                for (left, right) in pairs {
                    if $mask(compare(left, right)) as u32 != $all {
                        return false;
                    }
                }
                ta == tb
            }

            #[target_feature(enable=$feature)]
            pub(crate) unsafe fn words<const TRIAL: bool>(
                data: &[u32],
                needle: u32,
            ) -> Option<usize> {
                let (blocks, tail) = data.as_chunks::<$words>();
                let key = $word(needle as i32);
                search_blocks!(
                    blocks,
                    $words,
                    TRIAL,
                    |block: &[u32; $words]| {
                        // SAFETY: One whole group of initialized dwords.
                        $eq32(unsafe { $load(block.as_ptr().cast()) }, key)
                    },
                    |a, b| $or(a, b),
                    |v| {
                        if TRIAL {
                            let bits = $dword($cast(v)) as u32;
                            (bits != 0).then(|| bits.trailing_zeros() as usize)
                        } else {
                            let bits = $mask(v) as u32;
                            (bits != 0).then(|| bits.trailing_zeros() as usize / 4)
                        }
                    }
                );
                tail.iter()
                    .position(|v| *v == needle)
                    .map(|i| blocks.len() * $words + i)
            }

            #[target_feature(enable=$feature)]
            pub(crate) unsafe fn xor<const TRIAL: bool>(dst: &mut [u8], src: &[u8]) {
                xor_blocks!(dst, src, $bytes, TRIAL, $load, $store, $xor);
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
    _mm_xor_si128,
    _mm_or_si128,
    _mm_and_si128,
    _mm_setzero_si128,
    _mm_sub_epi8,
    _mm_sad_epu8,
    _mm_castsi128_ps,
    _mm_movemask_ps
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
    _mm256_xor_si256,
    _mm256_or_si256,
    _mm256_and_si256,
    _mm256_setzero_si256,
    _mm256_sub_epi8,
    _mm256_sad_epu8,
    _mm256_castsi256_ps,
    _mm256_movemask_ps
);

#[cfg(target_arch = "x86_64")]
impl Avx512 {
    #[target_feature(enable = "avx512f")]
    pub(crate) unsafe fn words(data: &[u32], needle: u32) -> Option<usize> {
        let (blocks, tail) = data.as_chunks::<16>();
        let key = _mm512_set1_epi32(needle as i32);
        search_blocks!(
            blocks,
            16,
            true,
            |block: &[u32; 16]| {
                // SAFETY: Exactly 16 dwords. This path needs F but not BW.
                unsafe { _mm512_cmpeq_epi32_mask(_mm512_loadu_si512(block.as_ptr().cast()), key) }
            },
            |a, b| a | b,
            |bits: u16| (bits != 0).then(|| bits.trailing_zeros() as usize)
        );
        tail.iter()
            .position(|v| *v == needle)
            .map(|i| blocks.len() * 16 + i)
    }

    #[target_feature(enable = "avx512f")]
    pub(crate) unsafe fn xor(dst: &mut [u8], src: &[u8]) {
        xor_blocks!(
            dst,
            src,
            64,
            true,
            _mm512_loadu_si512,
            _mm512_storeu_si512,
            _mm512_xor_si512
        );
    }

    #[target_feature(enable = "avx512f,avx512bw")]
    pub(crate) unsafe fn find(bytes: &[u8], needle: u8) -> Option<usize> {
        let (blocks, tail) = bytes.as_chunks::<64>();
        let key = _mm512_set1_epi8(needle as i8);
        search_blocks!(
            blocks,
            64,
            true,
            |block: &[u8; 64]| {
                // SAFETY: One complete vector of initialized bytes.
                unsafe { _mm512_cmpeq_epi8_mask(_mm512_loadu_si512(block.as_ptr().cast()), key) }
            },
            |a, b| a | b,
            |bits: u64| (bits != 0).then(|| bits.trailing_zeros() as usize)
        );
        tail.iter()
            .position(|v| *v == needle)
            .map(|i| blocks.len() * 64 + i)
    }

    #[target_feature(enable = "avx512f,avx512bw")]
    pub(crate) unsafe fn count(bytes: &[u8], needle: u8) -> usize {
        let (blocks, tail) = bytes.as_chunks::<64>();
        let key = _mm512_set1_epi8(needle as i8);
        let hits = |block: &[u8; 64]| {
            // SAFETY: No partial read. Keep all sixty-four mask bits.
            let bits =
                unsafe { _mm512_cmpeq_epi8_mask(_mm512_loadu_si512(block.as_ptr().cast()), key) };
            bits.count_ones() as usize
        };
        let (batches, rest) = blocks.as_chunks::<4>();
        let mut sums = [0usize; 4];
        for batch in batches {
            for (sum, block) in sums.iter_mut().zip(batch) {
                *sum += hits(block);
            }
        }
        sums.into_iter().sum::<usize>()
            + rest.iter().map(hits).sum::<usize>()
            + tail.iter().filter(|v| **v == needle).count()
    }

    #[target_feature(enable = "avx512f,avx512bw")]
    pub(crate) unsafe fn equal(a: &[u8], b: &[u8]) -> bool {
        let (aa, ta) = a.as_chunks::<64>();
        let (bb, tb) = b.as_chunks::<64>();
        let compare = |left: &[u8; 64], right: &[u8; 64]| {
            // SAFETY: Each input contains 64 initialized bytes.
            unsafe {
                _mm512_cmpeq_epi8_mask(
                    _mm512_loadu_si512(left.as_ptr().cast()),
                    _mm512_loadu_si512(right.as_ptr().cast()),
                )
            }
        };
        let mut pairs = aa.iter().zip(bb);
        if let Some((a, b)) = pairs.next()
            && compare(a, b) != u64::MAX
        {
            return false;
        }
        while pairs.len() >= 2 {
            let (a, b) = pairs.next().expect("complete pair");
            let (c, d) = pairs.next().expect("complete pair");
            if compare(a, b) & compare(c, d) != u64::MAX {
                return false;
            }
        }
        pairs.all(|(a, b)| compare(a, b) == u64::MAX) && ta == tb
    }
}
