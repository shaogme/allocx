use core::arch::aarch64::{
    uint8x16_t, vaddv_u8, vaddvq_u8, vandq_u8, vceqq_u8, vceqq_u32, vdupq_n_u8, vdupq_n_u32,
    veorq_u8, vget_high_u8, vget_low_u8, vld1q_u8, vld1q_u32, vminvq_u8, vreinterpretq_u8_u32,
    vst1q_u8,
};

pub(crate) struct Neon;

impl Neon {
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
    pub(crate) fn match3(bytes: &[u8; 16], needles: [u8; 3]) -> [u16; 3] {
        // SAFETY: Compiled NEON and a complete unaligned input.
        unsafe {
            let data = vld1q_u8(bytes.as_ptr());
            needles.map(|v| Self::mask(vceqq_u8(data, vdupq_n_u8(v))))
        }
    }

    pub(crate) fn find(bytes: &[u8], needle: u8) -> Option<usize> {
        let (blocks, tail) = bytes.as_chunks::<16>();
        for (i, block) in blocks.iter().enumerate() {
            // SAFETY: Each block contains 16 initialized bytes, NEON target.
            let m = unsafe { Self::mask(vceqq_u8(vld1q_u8(block.as_ptr()), vdupq_n_u8(needle))) };
            if m != 0 {
                return Some(i * 16 + m.trailing_zeros() as usize);
            }
        }
        tail.iter()
            .position(|v| *v == needle)
            .map(|i| blocks.len() * 16 + i)
    }

    pub(crate) fn count(bytes: &[u8], needle: u8) -> usize {
        let (blocks, tail) = bytes.as_chunks::<16>();
        let mut n = 0;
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

    pub(crate) fn equal(a: &[u8], b: &[u8]) -> bool {
        let (aa, ta) = a.as_chunks::<16>();
        let (bb, tb) = b.as_chunks::<16>();
        for (left, right) in aa.iter().zip(bb) {
            // SAFETY: Both inputs hold complete read-only groups on a NEON target.
            if unsafe { vminvq_u8(vceqq_u8(vld1q_u8(left.as_ptr()), vld1q_u8(right.as_ptr()))) }
                != 255
            {
                return false;
            }
        }
        ta == tb
    }

    pub(crate) fn words(data: &[u32], needle: u32) -> Option<usize> {
        let (blocks, tail) = data.as_chunks::<4>();
        for (i, block) in blocks.iter().enumerate() {
            // SAFETY: Four u32 lanes yield four identical mask bits per lane.
            let bits = unsafe {
                Self::mask(vreinterpretq_u8_u32(vceqq_u32(
                    vld1q_u32(block.as_ptr()),
                    vdupq_n_u32(needle),
                )))
            };
            if bits != 0 {
                return Some(i * 4 + bits.trailing_zeros() as usize / 4);
            }
        }
        tail.iter()
            .position(|v| *v == needle)
            .map(|i| blocks.len() * 4 + i)
    }

    pub(crate) fn xor(dst: &mut [u8], src: &[u8]) {
        let (out, to) = dst.as_chunks_mut::<16>();
        let (input, ti) = src.as_chunks::<16>();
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
