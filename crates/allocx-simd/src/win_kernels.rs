//! Restricted integer leaves for OS qualifications. Neither Rust AVX2 nor
//! Rust AVX512F target_feature closures describe these implementations.

use core::arch::asm;

#[cfg(test)]
use std::{is_x86_feature_detected, vec::Vec};

pub(crate) struct WinAvx2;

pub(crate) struct WinF;

impl WinAvx2 {
    // Full arrays carry the memory permission. Only volatile vector
    // registers explicitly named in the assembly are clobbered.
    unsafe fn byte_mask(chunk: &[u8; 32], key: u8) -> u32 {
        let mask: u32;
        // SAFETY: A complete readable block, AVX+AVX2 on all executing CPUs.
        unsafe {
            asm!(
                "vmovdqu ymm0, [{input}]",
                "vmovd xmm1, {key:e}",
                "vpbroadcastb ymm1, xmm1",
                "vpcmpeqb ymm0, ymm0, ymm1",
                "vpmovmskb {mask:e}, ymm0",
                input = in(reg) chunk.as_ptr(),
                key = in(reg) u32::from(key),
                mask = lateout(reg) mask,
                out("xmm0") _,
                out("xmm1") _,
                options(nostack, readonly, preserves_flags)
            );
        }
        mask
    }

    unsafe fn equal_mask(a: &[u8; 32], b: &[u8; 32]) -> u32 {
        let mask: u32;
        // SAFETY: Both inputs are complete blocks; the host qualified AVX2.
        unsafe {
            asm!(
                "vmovdqu ymm0, [{left}]",
                "vpcmpeqb ymm0, ymm0, ymmword ptr [{right}]",
                "vpmovmskb {mask:e}, ymm0",
                left = in(reg) a.as_ptr(),
                right = in(reg) b.as_ptr(),
                mask = lateout(reg) mask,
                out("xmm0") _,
                options(nostack, readonly, preserves_flags)
            );
        }
        mask
    }

    unsafe fn word_mask(chunk: &[u32; 8], key: u32) -> u32 {
        let mask: u32;
        // SAFETY: Complete readable block, AVX2. One mask bit per u32.
        unsafe {
            asm!(
                "vmovdqu ymm0, [{input}]",
                "vmovd xmm1, {key:e}",
                "vpbroadcastd ymm1, xmm1",
                "vpcmpeqd ymm0, ymm0, ymm1",
                "vmovmskps {mask:e}, ymm0",
                input = in(reg) chunk.as_ptr(),
                key = in(reg) key,
                mask = lateout(reg) mask,
                out("xmm0") _,
                out("xmm1") _,
                options(nostack, readonly, preserves_flags)
            );
        }
        mask
    }

    unsafe fn xor_block(dst: &mut [u8; 32], src: &[u8; 32]) {
        // SAFETY: Distinct full blocks with exclusive destination; AVX2.
        unsafe {
            asm!(
                "vmovdqu ymm0, [{dst}]",
                "vpxor ymm0, ymm0, ymmword ptr [{src}]",
                "vmovdqu [{dst}], ymm0",
                dst = in(reg) dst.as_mut_ptr(),
                src = in(reg) src.as_ptr(),
                out("xmm0") _,
                options(nostack, preserves_flags)
            );
        }
    }

    pub(crate) unsafe fn find(data: &[u8], key: u8) -> Option<usize> {
        let (blocks, tail) = data.as_chunks::<32>();
        for (i, part) in blocks.iter().enumerate() {
            // SAFETY: Full block; this leaf is only bound under AVX2.
            let mask = unsafe { Self::byte_mask(part, key) };
            if mask != 0 {
                return Some(i * 32 + mask.trailing_zeros() as usize);
            }
        }
        tail.iter()
            .position(|v| *v == key)
            .map(|p| blocks.len() * 32 + p)
    }

    pub(crate) unsafe fn count(data: &[u8], key: u8) -> usize {
        let (blocks, tail) = data.as_chunks::<32>();
        // count_ones is compiled at the application's ISA baseline, without
        // the Rust AVX2 target_feature closure (which could enable POPCNT).
        let full: usize = blocks
            .iter()
            .map(|part| {
                // SAFETY: Full block; this leaf is only bound under AVX2.
                unsafe { Self::byte_mask(part, key) }.count_ones() as usize
            })
            .sum();
        full + tail.iter().filter(|v| **v == key).count()
    }

    pub(crate) unsafe fn equal(a: &[u8], b: &[u8]) -> bool {
        let (a, a_tail) = a.as_chunks::<32>();
        let (b, b_tail) = b.as_chunks::<32>();
        a.iter().zip(b).all(|(left, right)| {
            // SAFETY: Full blocks; this leaf is only bound under AVX2.
            unsafe { Self::equal_mask(left, right) == u32::MAX }
        }) && a_tail == b_tail
    }

    pub(crate) unsafe fn words(data: &[u32], key: u32) -> Option<usize> {
        let (blocks, tail) = data.as_chunks::<8>();
        for (i, part) in blocks.iter().enumerate() {
            // SAFETY: Full block; this leaf is only bound under AVX2.
            let mask = unsafe { Self::word_mask(part, key) };
            if mask != 0 {
                return Some(i * 8 + mask.trailing_zeros() as usize);
            }
        }
        tail.iter()
            .position(|v| *v == key)
            .map(|p| blocks.len() * 8 + p)
    }

    pub(crate) unsafe fn xor(dst: &mut [u8], src: &[u8]) {
        let (dst, dst_tail) = dst.as_chunks_mut::<32>();
        let (src, src_tail) = src.as_chunks::<32>();
        for (d, s) in dst.iter_mut().zip(src) {
            // SAFETY: Full blocks and exclusive destination; AVX2.
            unsafe { Self::xor_block(d, s) };
        }
        for (d, s) in dst_tail.iter_mut().zip(src_tail) {
            *d ^= *s;
        }
    }
}

impl WinF {
    unsafe fn word_mask(chunk: &[u32; 16], key: u32) -> u32 {
        let mask: u32;
        // SAFETY: Full block, AVX512F and enabled ZMM/opmask state.
        unsafe {
            asm!(
                "vmovdqu32 zmm0, [{input}]",
                "vpbroadcastd zmm1, {key:e}",
                "vpcmpeqd k1, zmm0, zmm1",
                "kmovw {mask:e}, k1",
                input = in(reg) chunk.as_ptr(),
                key = in(reg) key,
                mask = lateout(reg) mask,
                out("xmm0") _,
                out("xmm1") _,
                out("k1") _,
                options(nostack, readonly, preserves_flags)
            );
        }
        mask
    }

    unsafe fn xor_block(dst: &mut [u8; 64], src: &[u8; 64]) {
        // SAFETY: Distinct full blocks; only AVX512F state is used.
        unsafe {
            asm!(
                "vmovdqu32 zmm0, [{dst}]",
                "vpxord zmm0, zmm0, zmmword ptr [{src}]",
                "vmovdqu32 [{dst}], zmm0",
                dst = in(reg) dst.as_mut_ptr(),
                src = in(reg) src.as_ptr(),
                out("xmm0") _,
                options(nostack, preserves_flags)
            );
        }
    }

    pub(crate) unsafe fn words(data: &[u32], key: u32) -> Option<usize> {
        let (blocks, tail) = data.as_chunks::<16>();
        for (i, part) in blocks.iter().enumerate() {
            // SAFETY: Full block; this leaf is only bound under AVX512F.
            let mask = unsafe { Self::word_mask(part, key) };
            if mask != 0 {
                return Some(i * 16 + mask.trailing_zeros() as usize);
            }
        }
        tail.iter()
            .position(|v| *v == key)
            .map(|p| blocks.len() * 16 + p)
    }

    pub(crate) unsafe fn xor(dst: &mut [u8], src: &[u8]) {
        let (dst, dst_tail) = dst.as_chunks_mut::<64>();
        let (src, src_tail) = src.as_chunks::<64>();
        for (d, s) in dst.iter_mut().zip(src) {
            // SAFETY: Full blocks and exclusive destination; AVX512F.
            unsafe { Self::xor_block(d, s) };
        }
        for (d, s) in dst_tail.iter_mut().zip(src_tail) {
            *d ^= *s;
        }
    }
}

#[test]
fn exact_instruction_leaves_match_portable_on_all_short_boundaries() {
    for start in 0..=3 {
        for n in 0..=257 {
            let src = [0x12; 261];
            let mut dst = [0xff; 261];
            let mut words = [0xab; 261];
            if n > 0 {
                words[start + n - 1] = u32::MAX;
            }
            let a = &mut dst[start..start + n];
            let b = &src[start..start + n];
            let w = &words[start..start + n];
            if is_x86_feature_detected!("avx2") {
                if n > 0 {
                    a[n - 1] = 0x12;
                }
                // SAFETY: Test runtime confirmed AVX2+XSTATE on this host.
                unsafe {
                    assert_eq!(WinAvx2::find(a, 0x12), n.checked_sub(1));
                    assert_eq!(WinAvx2::count(a, 0x12), usize::from(n > 0));
                    assert_eq!(WinAvx2::equal(a, b), n < 2);
                    assert_eq!(WinAvx2::words(w, u32::MAX), n.checked_sub(1));
                    WinAvx2::xor(a, b);
                    assert_eq!(WinAvx2::find(a, 0), n.checked_sub(1));
                    WinAvx2::xor(a, b);
                }
            }
            if is_x86_feature_detected!("avx512f") {
                let expected: Vec<_> = a.iter().zip(b).map(|(a, b)| a ^ b).collect();
                // SAFETY: Test runtime confirmed AVX512F+XSTATE.
                unsafe {
                    assert_eq!(WinF::words(w, u32::MAX), n.checked_sub(1));
                    WinF::xor(a, b);
                }
                assert_eq!(a, expected);
            }
        }
    }
}
