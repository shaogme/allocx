use core::arch::aarch64::{
    uint8x16_t, vaddlvq_u8, vaddv_u8, vaddvq_u8, vandq_u8, vceqq_u8, vceqq_u32, vdupq_n_u8,
    vdupq_n_u32, veorq_u8, vget_high_u8, vget_lane_u64, vget_low_u8, vld1q_u8, vld1q_u32,
    vmaxvq_u8, vmaxvq_u32, vminvq_u8, vorrq_u8, vorrq_u32, vreinterpret_u64_u8,
    vreinterpretq_u8_u32, vreinterpretq_u16_u8, vshrn_n_u16, vst1q_u8, vsubq_u8,
};

use crate::engine::Backend;

pub(crate) struct Neon;

impl Neon {
    pub(crate) const fn backend() -> Backend {
        Backend::Neon
    }

    #[inline]
    fn mask(bits: uint8x16_t) -> u16 {
        const WEIGHTS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
        // SAFETY: Static little-endian NEON target; each independent sum
        // is at most 255. The weight array contains all sixteen lanes.
        unsafe {
            let weighted = vandq_u8(bits, vld1q_u8(WEIGHTS.as_ptr()));
            u16::from(vaddv_u8(vget_low_u8(weighted)))
                | (u16::from(vaddv_u8(vget_high_u8(weighted))) << 8)
        }
    }

    #[inline]
    pub(crate) fn masks<const N: usize>(bytes: &[u8; 16], needles: [u8; N]) -> [u16; N] {
        // SAFETY: Compiled NEON and a complete unaligned input.
        unsafe {
            let data = vld1q_u8(bytes.as_ptr());
            needles.map(|v| Self::mask(vceqq_u8(data, vdupq_n_u8(v))))
        }
    }

    // One nibble for each input byte; this representation is only for
    // first-match search, never the public one-bit-per-lane fixed masks.
    #[inline]
    fn first(bits: uint8x16_t) -> Option<usize> {
        // SAFETY: Static little-endian NEON. Each lane is all zeros or ones.
        let packed = unsafe {
            let nibbles = vshrn_n_u16::<4>(vreinterpretq_u16_u8(bits));
            vget_lane_u64::<0>(vreinterpret_u64_u8(nibbles))
        };
        (packed != 0).then(|| packed.trailing_zeros() as usize / 4)
    }

    pub(crate) fn find<const TRIAL: bool>(bytes: &[u8], needle: u8) -> Option<usize> {
        let (blocks, tail) = bytes.as_chunks::<16>();
        let hits = |block: &[u8; 16]| {
            // SAFETY: Static NEON; each block contains sixteen initialized bytes.
            unsafe { vceqq_u8(vld1q_u8(block.as_ptr()), vdupq_n_u8(needle)) }
        };
        let mut rest = blocks;
        if TRIAL && let Some((head, after)) = blocks.split_first() {
            if let Some(lane) = Self::first(hits(head)) {
                return Some(lane);
            }
            let (pairs, last) = after.as_chunks::<2>();
            for (i, [a, b]) in pairs.iter().enumerate() {
                let (lo, hi) = (hits(a), hits(b));
                // SAFETY: Static NEON; the OR is only a rejection test.
                if unsafe { vmaxvq_u8(vorrq_u8(lo, hi)) } != 0 {
                    if let Some(k) = Self::first(lo) {
                        return Some((2 * i + 1) * 16 + k);
                    }
                    if let Some(k) = Self::first(hi) {
                        return Some((2 * i + 2) * 16 + k);
                    }
                }
            }
            rest = last;
        }
        for (i, block) in rest.iter().enumerate() {
            let m = Self::mask(hits(block));
            if m != 0 {
                return Some((blocks.len() - rest.len() + i) * 16 + m.trailing_zeros() as usize);
            }
        }
        tail.iter()
            .position(|v| *v == needle)
            .map(|i| blocks.len() * 16 + i)
    }

    pub(crate) fn count<const TRIAL: bool>(bytes: &[u8], needle: u8) -> usize {
        let (mut blocks, tail) = bytes.as_chunks::<16>();
        let mut n = 0;
        if TRIAL && blocks.len() >= 4 {
            let (batches, rest) = blocks.as_chunks::<4>();
            for window in batches.chunks(255) {
                // SAFETY: Static NEON, initialized inputs, at most 255 updates
                // per byte and at most 4080 per independent widened sum.
                unsafe {
                    let mut sums = [vdupq_n_u8(0); 4];
                    for batch in window {
                        for (sum, block) in sums.iter_mut().zip(batch) {
                            let hit = vceqq_u8(vld1q_u8(block.as_ptr()), vdupq_n_u8(needle));
                            *sum = vsubq_u8(*sum, hit);
                        }
                    }
                    for sum in sums {
                        n += usize::from(vaddlvq_u8(sum));
                    }
                }
            }
            blocks = rest;
        }
        for block in blocks {
            // SAFETY: Each complete input contributes up to sixteen ones.
            let ones = unsafe {
                let matched = vceqq_u8(vld1q_u8(block.as_ptr()), vdupq_n_u8(needle));
                vaddvq_u8(vandq_u8(matched, vdupq_n_u8(1)))
            };
            n += usize::from(ones);
        }
        n + tail.iter().filter(|v| **v == needle).count()
    }

    pub(crate) fn equal<const TRIAL: bool>(a: &[u8], b: &[u8]) -> bool {
        let (aa, ta) = a.as_chunks::<16>();
        let (bb, tb) = b.as_chunks::<16>();
        let compare = |left: &[u8; 16], right: &[u8; 16]| {
            // SAFETY: Both arrays contain sixteen initialized bytes.
            unsafe { vceqq_u8(vld1q_u8(left.as_ptr()), vld1q_u8(right.as_ptr())) }
        };
        let mut pairs = aa.iter().zip(bb);
        if TRIAL {
            while pairs.len() >= 2 {
                let (a, b) = pairs.next().expect("complete pair");
                let (c, d) = pairs.next().expect("complete pair");
                // SAFETY: Static NEON, AND keeps a mismatch from either pair.
                if unsafe { vminvq_u8(vandq_u8(compare(a, b), compare(c, d))) } != 255 {
                    return false;
                }
            }
        }
        for (left, right) in pairs {
            // SAFETY: Static NEON.
            if unsafe { vminvq_u8(compare(left, right)) } != 255 {
                return false;
            }
        }
        ta == tb
    }

    pub(crate) fn words<const TRIAL: bool>(data: &[u32], needle: u32) -> Option<usize> {
        let (blocks, tail) = data.as_chunks::<4>();
        let matches = |block: &[u32; 4]| {
            // SAFETY: Static NEON and four complete words.
            unsafe { vceqq_u32(vld1q_u32(block.as_ptr()), vdupq_n_u32(needle)) }
        };
        let mut rest = blocks;
        if TRIAL {
            let (pairs, last) = blocks.as_chunks::<2>();
            for (i, [a, b]) in pairs.iter().enumerate() {
                // SAFETY: Static NEON. Only locate a word on a real hit.
                if unsafe { vmaxvq_u32(vorrq_u32(matches(a), matches(b))) } != 0 {
                    return a
                        .iter()
                        .chain(b)
                        .position(|&v| v == needle)
                        .map(|k| i * 8 + k);
                }
            }
            rest = last;
        }
        for (i, block) in rest.iter().enumerate() {
            // SAFETY: Four u32 lanes yield four identical mask bits per lane.
            let bits = unsafe { Self::mask(vreinterpretq_u8_u32(matches(block))) };
            if bits != 0 {
                return Some(
                    (blocks.len() - rest.len() + i) * 4 + bits.trailing_zeros() as usize / 4,
                );
            }
        }
        tail.iter()
            .position(|v| *v == needle)
            .map(|i| blocks.len() * 4 + i)
    }

    pub(crate) fn xor<const TRIAL: bool>(dst: &mut [u8], src: &[u8]) {
        let (mut out, to) = dst.as_chunks_mut::<16>();
        let (mut input, ti) = src.as_chunks::<16>();
        if TRIAL {
            let (pairs, last) = out.as_chunks_mut::<2>();
            let (rhs, rest) = input.as_chunks::<2>();
            for ([a, b], [x, y]) in pairs.iter_mut().zip(rhs) {
                let pa = a.as_mut_ptr();
                let pb = b.as_mut_ptr();
                // SAFETY: Static NEON. Four complete arrays; two disjoint outputs.
                unsafe {
                    let first = veorq_u8(vld1q_u8(pa), vld1q_u8(x.as_ptr()));
                    let second = veorq_u8(vld1q_u8(pb), vld1q_u8(y.as_ptr()));
                    vst1q_u8(pa, first);
                    vst1q_u8(pb, second);
                }
            }
            out = last;
            input = rest;
        }
        for (d, s) in out.iter_mut().zip(input) {
            // SAFETY: Complete exclusive destination, disjoint initialized input.
            let p = d.as_mut_ptr();
            unsafe { vst1q_u8(p, veorq_u8(vld1q_u8(p), vld1q_u8(s.as_ptr()))) };
        }
        for (d, s) in to.iter_mut().zip(ti) {
            *d ^= *s;
        }
    }
}
