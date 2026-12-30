use std::{array, sync::OnceLock};

use allocx_simd::{
    Backend, Block16, Capabilities, Engine, HostProbe, InitError, KernelClass, LengthMismatch,
    Mask4, Mask16, Mode, Needles3, Operation, Policy, Reason, U8x16, U32x4, Unit,
};

#[cfg(all(
    target_os = "linux",
    target_vendor = "unknown",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    target_has_atomic = "32",
    any(target_env = "gnu", target_env = "musl"),
    target_arch = "x86_64",
    feature = "runtime-dispatch",
    not(miri)
))]
use allocx_simd::InitStatus;

const ALL: [Backend; 6] = [
    Backend::Scalar,
    Backend::Sse2,
    Backend::Avx2,
    Backend::Avx512F,
    Backend::Avx512Bw,
    Backend::Neon,
];

fn qualify() -> Engine {
    static PROFILE: OnceLock<Engine> = OnceLock::new();
    *PROFILE.get_or_init(|| {
        let before = Engine::current();
        let floor = Capabilities::for_build();
        let before_caps = Capabilities::current();
        assert_eq!(before_caps, floor);
        let initial = before.with_candidates().explain(Operation::FindByte, 128);
        // SAFETY: Test hosts must expose a stable, homogeneous user CPU
        // feature set, with CPUID and OS-enabled XGETBV available on x86.
        let engine = match unsafe { Engine::initialize_on_qualified_host(HostProbe::LocalCpuid) } {
            Ok(engine) => engine,
            Err(InitError::Unavailable | InitError::BuildOnly(_)) => before,
            Err(e) => panic!("unexpected qualification failure: {e:?}"),
        };
        assert_eq!(before_caps, Capabilities::for_build());
        let caps = Capabilities::current();
        assert_eq!(caps.restrict(Policy::ScalarOnly), Capabilities::scalar());
        assert!(!caps.supports(KernelClass::Avx512FAndDq) || caps.supports(KernelClass::Avx512F));
        assert!(!caps.supports(KernelClass::Avx512FAndBw) || caps.supports(KernelClass::Avx512F));
        assert!(!caps.supports(KernelClass::ArmAes) || caps.supports(KernelClass::Neon));
        #[cfg(all(
            target_os = "linux",
            target_vendor = "unknown",
            target_pointer_width = "64",
            target_endian = "little",
            target_abi = "",
            target_has_atomic = "32",
            any(target_env = "gnu", target_env = "musl"),
            target_arch = "x86_64",
            feature = "runtime-dispatch",
            not(miri)
        ))]
        if matches!(Engine::initialization_status(), InitStatus::Ready(_)) {
            use std::is_x86_feature_detected as has;
            let avx2 = has!("avx2")
                && has!("avx")
                && has!("popcnt")
                && has!("sse4.2")
                && has!("sse4.1")
                && has!("ssse3")
                && has!("sse3");
            let f = avx2 && has!("avx512f") && has!("fma") && has!("f16c");
            for (class, native) in [
                (KernelClass::Avx2, avx2),
                (KernelClass::Avx512F, f),
                (KernelClass::Avx512FAndDq, f && has!("avx512dq")),
                (KernelClass::Avx512FAndBw, f && has!("avx512bw")),
                (KernelClass::AesXmm, has!("aes") && has!("sse2")),
            ] {
                assert_eq!(
                    caps.supports(class),
                    floor.supports(class) || native,
                    "{class:?}"
                );
            }
        }
        assert_eq!(
            before.with_candidates().explain(Operation::FindByte, 128),
            initial
        );
        assert_eq!(
            Engine::for_build()
                .with_candidates()
                .explain(Operation::FindByte, 128),
            initial
        );
        assert_eq!(
            Engine::current()
                .with_candidates()
                .explain(Operation::FindByte, 128),
            engine.with_candidates().explain(Operation::FindByte, 128)
        );
        engine
    })
}

#[test]
fn mask_bit_order_and_duplicate_needles() {
    let limit = if cfg!(miri) { 8 } else { u16::MAX };
    for pattern in 0..=limit {
        let bytes = array::from_fn(|i| if pattern & (1 << i) != 0 { 0xff } else { 0xc0 });
        let masks = Block16::match3(&bytes, Needles3([0xff, 0xc0, 0xff]));
        let m = Mask16::from_bits(pattern);
        assert_eq!(masks.0, [m, !m, m]);
        assert_eq!(Block16::match1(&bytes, 0xff), m);
        assert_eq!(Block16::match2(&bytes, [0xc0, 0xff]), [!m, m]);
        assert_eq!(m.first(), bytes.iter().position(|b| *b == 0xff));
        assert_eq!(
            m.count() as usize,
            bytes.iter().filter(|b| **b == 0xff).count()
        );
        assert_eq!(
            m.select(U8x16::splat(0xff), U8x16::splat(0xc0)).to_array(),
            bytes
        );
        assert_eq!(U8x16::from_array(bytes).eq_mask(U8x16::splat(0xff)), m);
        assert_eq!((m & !m).bits(), 0);
        assert_eq!((m | !m).bits(), u16::MAX);
    }
    let mut bytes = [0; 16];
    bytes[7] = 0x80;
    bytes[8] = 0xc0;
    bytes[15] = 0xff;
    for key in 0..=u8::MAX {
        let keys = [key, 0xc0, 0xff];
        let masks = Block16::match3(&bytes, Needles3(keys));
        for (mask, k) in masks.0.into_iter().zip(keys) {
            for (i, byte) in bytes.into_iter().enumerate() {
                assert_eq!(mask.bits() >> i & 1, u16::from(k == byte));
            }
        }
        assert_eq!(
            U8x16::splat(key).lt_mask(U8x16::splat(128)).bits(),
            if key < 128 { u16::MAX } else { 0 }
        );
    }
}

#[test]
fn wrapping_and_unsigned_words() {
    let words = U32x4::from_array([0, 0x7fff_ffff, 0x8000_0000, u32::MAX]);
    let mid = U32x4::splat(0x8000_0000);
    assert_eq!(words.lt_mask(mid).bits(), 3);
    assert_eq!(words.eq_mask(mid).first(), Some(2));
    assert_eq!(words.wrapping_add(U32x4::splat(1)).to_array()[3], 0);
    assert_eq!(words.wrapping_sub(U32x4::splat(1)).to_array()[0], u32::MAX);
    assert_eq!(words ^ !words, U32x4::splat(u32::MAX));
    assert_eq!(words & mid, U32x4::from_array([0, 0, 1 << 31, 1 << 31]));
    assert_eq!(Mask4::from_bits(0xff).count(), 4);
    assert_eq!((!Mask4::from_bits(0xf1)).bits(), 14);
    assert_eq!(
        Mask4::from_bits(5).select(words, mid).to_array(),
        [0, 1 << 31, 1 << 31, 1 << 31]
    );
    let z = U8x16::splat(0);
    assert_eq!(z.wrapping_sub(U8x16::splat(1)), !z);
    assert_eq!((!z).wrapping_add(U8x16::splat(1)), z);
}

#[test]
fn qualified_rows_have_independent_cutoffs() {
    assert_eq!(size_of::<Engine>(), 2 * size_of::<usize>());
    let engine = qualify();
    let e = engine.with_candidates();
    let narrow = e.restrict(Policy::NoAvx512);
    let portable = e
        .restrict(Policy::ScalarOnly)
        .restrict(Policy::NoAvx512)
        .with_candidates();
    assert!(narrow.bind_find(Backend::Avx512Bw).is_err());
    assert!(narrow.bind_equal(Backend::Avx512Bw).is_err());
    assert!(narrow.bind_count(Backend::Avx512Bw).is_err());
    assert!(narrow.bind_find_u32(Backend::Avx512F).is_err());
    assert!(narrow.bind_xor(Backend::Avx512F).is_err());
    assert!(e.bind_find(Backend::Avx512F).is_err());
    assert!(e.bind_find_u32(Backend::Avx512Bw).is_err());
    assert!(e.bind_xor(Backend::Avx512Bw).is_err());
    for b in ALL {
        assert_eq!(portable.bind_find(b).is_ok(), b == Backend::Scalar);
        if let Ok(count) = e.bind_count(b) {
            let s = count.explain(129);
            assert_eq!(s.backend, b);
            assert_eq!(s.unit, Unit::Byte);
            assert_eq!(s.reason, Reason::Bound);
            assert_eq!(s.tail, 129 % s.width);
            assert_eq!(count.explain(s.width - 1).backend, Backend::Scalar);
        }
    }
    assert_eq!(e.explain(Operation::FindU32, 15).unit, Unit::U32);
    assert_eq!(e.explain(Operation::FindU32, 3).backend, Backend::Scalar);
    assert_eq!(e.explain(Operation::FindByte, 15).backend, Backend::Scalar);
    if e.bind_find(Backend::Avx512Bw).is_ok() {
        assert_eq!(
            engine.explain(Operation::FindByte, 64).backend,
            Backend::Sse2
        );
        assert_eq!(e.explain(Operation::FindByte, 31).backend, Backend::Sse2);
        assert_eq!(e.explain(Operation::FindByte, 32).backend, Backend::Avx2);
        assert_eq!(e.explain(Operation::FindByte, 63).backend, Backend::Avx2);
        assert_eq!(
            e.explain(Operation::BytesEqual, 64).backend,
            Backend::Avx512Bw
        );
        assert_eq!(e.explain(Operation::CountByte, 65).tail, 1);
        assert_eq!(e.explain(Operation::FindU32, 16).backend, Backend::Avx512F);
        assert_eq!(e.explain(Operation::XorInto, 64).backend, Backend::Avx512F);
        assert_eq!(
            narrow.explain(Operation::FindByte, 64).backend,
            Backend::Avx2
        );
    }
    #[cfg(all(
        target_arch = "x86_64",
        not(miri),
        target_os = "linux",
        target_vendor = "unknown",
        target_pointer_width = "64",
        target_endian = "little",
        target_abi = "",
        target_has_atomic = "32",
        feature = "runtime-dispatch",
        any(target_env = "gnu", target_env = "musl")
    ))]
    {
        let avx = is_x86_feature_detected!("avx2") && is_x86_feature_detected!("popcnt");
        let f = avx
            && is_x86_feature_detected!("avx512f")
            && is_x86_feature_detected!("f16c")
            && is_x86_feature_detected!("fma");
        assert!(e.bind_find(Backend::Sse2).is_ok());
        assert_eq!(e.bind_find(Backend::Avx2).is_ok(), avx);
        assert_eq!(e.bind_find_u32(Backend::Avx512F).is_ok(), f);
        assert_eq!(
            e.bind_find(Backend::Avx512Bw).is_ok(),
            f && is_x86_feature_detected!("avx512bw")
        );
    }
    #[cfg(all(
        target_arch = "aarch64",
        target_feature = "neon",
        target_endian = "little",
        not(miri)
    ))]
    assert_eq!(e.explain(Operation::FindByte, 64).backend, Backend::Neon);
}

fn compare_bytes(a: &[u8], offset: usize) {
    let n = a.len();
    let start = 1 + (offset * 17 + 11) % 64;
    let mut dst = vec![33; n + 66];
    dst[start..start + n].copy_from_slice(a);
    for e in [qualify(), qualify().with_candidates()] {
        assert!(e.bytes_equal(a, a));
        assert!(!e.bytes_equal(a, &dst));
        let original = dst.clone();
        assert_eq!(e.xor_into(&mut dst, a), Err(LengthMismatch));
        assert_eq!(dst, original);
        for key in [0, 128, 192, 255] {
            let first = a.iter().position(|x| *x == key);
            let total = a.iter().filter(|x| **x == key).count();
            assert_eq!(e.find_byte(a, key), first);
            assert_eq!(e.count_byte(a, key), total);
            for b in ALL {
                if let Ok(find) = e.bind_find(b) {
                    assert_eq!(find.run(a, key), first);
                }
                if let Ok(count) = e.bind_count(b) {
                    assert_eq!(count.run(a, key), total);
                }
            }
        }
        let mut expected = dst.clone();
        expected[start..start + n].fill(0);
        let mut output = dst.clone();
        e.xor_into(&mut output[start..start + n], a).expect("valid");
        assert_eq!(output, expected);
        for b in ALL {
            if let Ok(equal) = e.bind_equal(b) {
                assert!(equal.run(a, &dst[start..start + n]));
                assert!(!equal.run(a, &dst));
                if n > 0 {
                    for i in [0, n - 1] {
                        dst[start + i] ^= 1;
                        assert!(!equal.run(a, &dst[start..start + n]));
                        dst[start + i] ^= 1;
                    }
                }
            }
            if let Ok(xor) = e.bind_xor(b) {
                let mut output = dst.clone();
                assert_eq!(xor.run(&mut output, a), Err(LengthMismatch));
                assert_eq!(output, dst);
                xor.run(&mut output[start..start + n], a).expect("valid");
                assert_eq!(output, expected);
                xor.run(&mut output[start..start + n], a).expect("valid");
                assert_eq!(output, dst);
            }
        }
    }
}

fn check_length(n: usize, offset: usize) {
    let mut bytes: Vec<_> = (0..n + offset).map(|i| (i % 251) as u8).collect();
    if n > 0 {
        bytes[offset + n - 1] = 255;
    }
    compare_bytes(&bytes[offset..], offset);
    let mut words = vec![1_u32; offset + n];
    if n > 0 {
        words[offset + n - 1] = 0x8000_0000;
    }
    let a = &words[offset..];
    for key in [1, 0x8000_0000, u32::MAX] {
        let first = a.iter().position(|v| *v == key);
        for e in [qualify(), qualify().with_candidates()] {
            assert_eq!(e.find_u32(a, key), first);
            for b in ALL {
                if let Ok(find) = e.bind_find_u32(b) {
                    assert_eq!(find.run(a, key), first);
                }
            }
        }
    }
}

#[test]
fn differential_all_available_rows_and_tails() {
    if cfg!(miri) {
        for n in [0, 1, 15, 16, 17, 65] {
            check_length(n, 3);
        }
    } else {
        for offset in 0..64 {
            for n in 0..=257 {
                check_length(n, offset);
            }
        }
        for n in [511, 512, 513, 1023, 1024, 1025, 4095, 4096, 4097, 65536] {
            check_length(n, 17);
        }
    }
}

#[test]
fn restrictions_intersect_and_bindings_keep_their_original_permission() {
    let full = qualify().with_candidates();
    let left = full.restrict(Policy::ScalarOnly).restrict(Policy::NoAvx512);
    let right = full
        .restrict(Policy::NoAvx512)
        .restrict(Policy::ScalarOnly)
        .with_candidates();
    for engine in [left, right] {
        for b in ALL {
            let permitted = b == Backend::Scalar;
            assert_eq!(engine.bind_find(b).is_ok(), permitted);
            assert_eq!(engine.bind_count(b).is_ok(), permitted);
            assert_eq!(engine.bind_equal(b).is_ok(), permitted);
            assert_eq!(engine.bind_find_u32(b).is_ok(), permitted);
            assert_eq!(engine.bind_xor(b).is_ok(), permitted);
        }
    }
    for op in [
        Operation::FindByte,
        Operation::CountByte,
        Operation::BytesEqual,
        Operation::FindU32,
        Operation::XorInto,
    ] {
        let smaller = full.restrict(Policy::NoAvx512);
        for n in [0, 3, 4, 15, 16, 31, 32, 63, 64, 65, usize::MAX] {
            assert_eq!(left.explain(op, n), right.explain(op, n));
            assert_eq!(
                smaller.explain(op, n),
                smaller.restrict(Policy::NoAvx512).explain(op, n)
            );
            let plan = full.explain(op, n);
            assert_eq!(plan.mode, Mode::Candidates);
            assert_eq!(plan.tail, n % plan.width);
            let automatic = qualify().explain(op, n);
            assert_eq!(automatic.mode, Mode::Automatic);
            assert_eq!(
                automatic.threshold,
                Some(if automatic.backend == Backend::Scalar {
                    0
                } else {
                    automatic.width
                })
            );
        }
    }
    if let Ok(xor) = full.bind_xor(Backend::Avx512F) {
        let short = xor.explain(63);
        assert_eq!(short.mode, Mode::Bound);
        let skipped = short.skipped.expect("short");
        assert_eq!(skipped.width, 64);
        assert_eq!(skipped.reason, Reason::Short);
        assert_eq!(skipped.backend, Backend::Avx512F);
        let mut buf = [0; 64];
        xor.run(&mut buf, &[255; 64]).expect("existing binding");
        assert_eq!(buf, [255; 64]);
    }
}

#[test]
#[cfg(not(miri))]
fn all_offsets_tags_and_sentinels_have_exact_masks() {
    let mut input = [0u8; 31];
    for offset in 0..16 {
        let bytes: &mut [u8; 16] = (&mut input[offset..offset + 16]).try_into().expect("group");
        for tag in 0..128 {
            for slot in 0..16 {
                for (i, v) in bytes.iter_mut().enumerate() {
                    *v = match (i + slot) % 3 {
                        0 => 0xff,
                        1 => 0x80,
                        _ => tag ^ 1,
                    };
                }
                bytes[slot] = tag;
                let keys = [tag, 0xff, 0x80];
                let expected = keys.map(|key| {
                    let mut bits = 0;
                    for (i, v) in bytes.iter().enumerate() {
                        if *v == key {
                            bits |= 1 << i;
                        }
                    }
                    Mask16::from_bits(bits)
                });
                assert_eq!(Block16::match1(bytes, 0xff), expected[1]);
                assert_eq!(
                    Block16::match2(bytes, [tag, 0xff]),
                    [expected[0], expected[1]]
                );
                assert_eq!(Block16::match3(bytes, Needles3(keys)).0, expected);
            }
        }
    }
}

#[test]
#[cfg(not(miri))]
fn independent_counts_flush_before_a_byte_wraps() {
    let candidate = qualify().with_candidates();
    for backend in ALL {
        let Ok(count) = candidate.bind_count(backend) else {
            continue;
        };
        let width = count.explain(1024).width;
        for steps in [254, 255, 256, 509, 510, 511] {
            let center = steps * width * 4;
            for n in [center - 1, center, center + 1] {
                let mut data = vec![0xff; n];
                assert_eq!(count.run(&data, 0xff), n);
                assert_eq!(count.run(&data, 0), 0);
                for v in data.iter_mut().step_by(2) {
                    *v = 0;
                }
                assert_eq!(count.run(&data, 0), n.div_ceil(2));
                assert_eq!(count.run(&data, 0xff), n / 2);
            }
        }
    }
}

#[test]
#[cfg(not(miri))]
fn earliest_block_beats_earliest_lane_and_differences_do_not_cancel() {
    let e = qualify().with_candidates();
    for b in ALL {
        if let Ok(f) = e.bind_find(b) {
            let w = f.explain(1024).width;
            for block in 2..=9 {
                let mut a = vec![0; 12 * w + 1];
                a[block * w - 1] = 0xff;
                a[block * w] = 0xff;
                assert_eq!(f.run(&a, 0xff), Some(block * w - 1));
            }
        }
        if let Ok(f) = e.bind_find_u32(b) {
            let w = f.explain(1024).width;
            for block in 2..=9 {
                let mut a = vec![0; 12 * w + 1];
                a[block * w - 1] = u32::MAX;
                a[block * w] = u32::MAX;
                assert_eq!(f.run(&a, u32::MAX), Some(block * w - 1));
            }
        }
        if let Ok(eq) = e.bind_equal(b) {
            let w = eq.explain(1024).width;
            let a = vec![9; 12 * w + 2];
            assert!(eq.run(&a[..a.len() - 1], &a[1..]));
            let mut c = a.clone();
            c[w] ^= 0x20;
            c[w * 2] ^= 0x20;
            assert!(!eq.run(&a, &c));
        }
    }
}
