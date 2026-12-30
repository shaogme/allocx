use allocx_bitvec::{BitBytesError, BitVec, ReserveError, ReservePolicy};
use allocx_core::{Release, TryCloneIn, TryFromIterIn};
use allocx_testkit::{ModelAllocator, ModelConfig};
use bit_vec::BitVec as Reference;
use core::{
    hash::{Hash, Hasher},
    mem::size_of,
};
use std::hash::DefaultHasher;

const W: usize = usize::BITS as usize;

fn alloc() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 8192,
        max_alignment: 64,
        max_metadata_records: 12,
    })
    .expect("model")
}

fn assert_bits<A: Release>(bits: &BitVec<A>, expected: &[bool]) {
    assert_eq!(bits.len(), expected.len());
    assert!(bits.iter().eq(expected.iter().copied()));
    assert!(bits.iter().rev().eq(expected.iter().rev().copied()));
    assert!(
        bits.ones().eq(expected
            .iter()
            .enumerate()
            .filter_map(|(i, b)| b.then_some(i)))
    );
    assert_eq!(bits.count_ones(), expected.iter().filter(|b| **b).count());
    assert_eq!(bits.any(), expected.iter().any(|b| *b));
    assert_eq!(bits.all(), expected.iter().all(|b| *b));
    let mut out = vec![0xff; bits.len().div_ceil(8)];
    bits.write_lsb0_bytes(&mut out).expect("size");
    let mut reference = Reference::new();
    for &v in expected {
        reference.push(v);
    }
    let little: Vec<_> = reference
        .to_bytes()
        .into_iter()
        .map(u8::reverse_bits)
        .collect();
    assert_eq!(out, little);
}

#[test]
fn exhaustive_small_and_portable_bytes() {
    let a = alloc();
    let size: usize = if cfg!(miri) { 4 } else { 9 };
    for n in 0..=size {
        for mask in 0..1usize << n {
            let oracle: Vec<_> = (0..n).map(|i| mask & (1 << i) != 0).collect();
            let bits = BitVec::try_from_iter_in(oracle.iter().copied(), &a)
                .ok()
                .expect("bit build");
            assert_bits(&bits, &oracle);
            let mut out = vec![0xff; n.div_ceil(8)];
            bits.write_lsb0_bytes(&mut out).expect("canonical out");
            let round = BitVec::try_from_lsb0_bytes_in(&out, n, &a).expect("canonical in");
            assert_eq!(bits, round);
        }
    }
    let bits = BitVec::try_from_lsb0_bytes_in(&[0x81, 0x01], 9, &a).expect("9-bit vector");
    assert_eq!(bits.ones().collect::<Vec<_>>(), [0, 7, 8]);
    assert!(matches!(
        BitVec::try_from_lsb0_bytes_in(&[0x81, 0x81], 9, &a),
        Err(BitBytesError::NonZeroPadding)
    ));
    assert!(matches!(
        BitVec::try_from_lsb0_bytes_in(&[1], 0, &a),
        Err(BitBytesError::Length(fault)) if fault.expected_bytes() == 0 && fault.actual_bytes() == 1
    ));
    let mut bad = [0xee];
    assert!(bits.write_lsb0_bytes(&mut bad).is_err());
    assert_eq!(bad, [0xee]);
}

#[test]
fn bulk_append_all_offsets_preserves_carry_and_new_tail() {
    let a = alloc();
    let offsets: Vec<usize> = if cfg!(miri) {
        vec![0, 1, W - 1]
    } else {
        (0..W).collect()
    };
    for offset in offsets {
        for width in [0, 1, 7, W - 1, W, W + 1, 2 * W - 1, 2 * W + 1] {
            let mut oracle: Vec<_> = (0..W + offset).map(|i| i % 3 == 2).collect();
            let tail: Vec<_> = (0..width).map(|i| i % 11 != 6).collect();
            let mut bits = BitVec::try_from_iter_in(oracle.iter().copied(), &a)
                .ok()
                .expect("first");
            let other = BitVec::try_from_iter_in(tail.iter().copied(), &a)
                .ok()
                .expect("other");
            bits.try_extend_bits_from(&other, ReservePolicy::exact())
                .expect("append");
            oracle.extend_from_slice(&tail);
            assert_bits(&bits, &oracle);
        }
    }
}

#[test]
fn randomized_resize_never_publishes_discarded_or_uninitialized_bits() {
    let a = alloc();
    let mut bits = BitVec::new_in(&a);
    let mut expected = Vec::new();
    let mut x = 0x125abb19usize;
    for i in 0..if cfg!(miri) { 25 } else { 1750 } {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        let v = x & 0x1000 == 0;
        let n = (x >> 5) % (3 * W + 9);
        match x % 9 {
            0 => {
                bits.try_resize_bits(n, v, ReservePolicy::grow())
                    .expect("resize");
                expected.resize(n, v);
            }
            1 => {
                bits.truncate_bits(n);
                expected.truncate(n);
            }
            2 => {
                assert_eq!(bits.pop(), expected.pop());
            }
            3 => {
                bits.invert();
                for b in &mut expected {
                    *b = !*b;
                }
            }
            4 => {
                bits.fill(v);
                expected.fill(v);
            }
            5 | 6 => {
                bits.try_push(v).expect("push");
                expected.push(v);
            }
            7 => {
                let old = bits.replace_bit(n, v);
                if n < expected.len() {
                    assert_eq!(old, Ok(expected[n]));
                    expected[n] = v;
                } else {
                    let err = old.expect_err("outside");
                    assert_eq!((err.index(), err.bit_len()), (n, expected.len()));
                }
            }
            _ => {
                bits.try_resize_bits(n, v, ReservePolicy::exact())
                    .expect("resize");
                expected.resize(n, v);
            }
        }
        if i % 5 == 0 {
            assert_bits(&bits, &expected);
        }
    }
    assert_bits(&bits, &expected);
}

#[test]
fn word_ops_mismatches_cloning_and_hash_ignore_capacity() {
    let a = alloc();
    let b = alloc();
    for n in [0, 1, 7, 8, 9, W - 1, W, W + 1, 2 * W, 2 * W + 1] {
        let xs: Vec<_> = (0..n).map(|i| i % 3 != 0).collect();
        let ys: Vec<_> = (0..n).map(|i| i % 5 == 1).collect();
        let v = BitVec::try_from_iter_in(xs.iter().copied(), &a)
            .ok()
            .expect("left");
        let right = BitVec::try_from_iter_in(ys.iter().copied(), &b)
            .ok()
            .expect("right");
        let mut r = TryCloneIn::try_clone_in(&v, &b).expect("clone");
        r.try_reserve_bits(100).expect("grow independently");
        assert_eq!(v, r);
        let hash = |v: &BitVec<&ModelAllocator>| {
            let mut h = DefaultHasher::new();
            v.hash(&mut h);
            h.finish()
        };
        assert_eq!(hash(&v), hash(&r));
        r.and_assign(&right).expect("lengths");
        assert_bits(
            &r,
            &xs.iter().zip(&ys).map(|(&a, &b)| a & b).collect::<Vec<_>>(),
        );
        r = v.try_clone_in(&b).expect("clone");
        r.or_assign(&right).expect("lengths");
        assert_bits(
            &r,
            &xs.iter().zip(&ys).map(|(&a, &b)| a | b).collect::<Vec<_>>(),
        );
        r = v.try_clone_in(&b).expect("clone");
        r.xor_assign(&right).expect("lengths");
        assert_bits(
            &r,
            &xs.iter().zip(&ys).map(|(&a, &b)| a ^ b).collect::<Vec<_>>(),
        );
        r.try_push(true).expect("change length");
        let before = r.try_clone_in(&a).expect("snapshot");
        assert_eq!(r.and_assign(&v).expect_err("unequal").right_len(), n);
        assert!(r.xor_assign(&v).is_err());
        assert!(r.or_assign(&v).is_err());
        assert_eq!(r, before);
    }
}

#[test]
fn checked_limits_and_iterator_positions() {
    let a = alloc();
    let mut bits = BitVec::new_in(&a);
    assert_eq!(bits.allocation_request(), None);
    assert_eq!(bits.try_push_reserved(true), Err(true));
    bits.try_push(true).expect("first");
    assert_eq!(
        bits.try_reserve_bits(usize::MAX),
        Err(ReserveError::CapacityOverflow)
    );
    let mut empty = BitVec::new_in(&a);
    assert!(
        empty
            .try_reserve_bits_with(usize::MAX, ReservePolicy::exact())
            .is_err()
    );
    assert_eq!(empty.requested_bytes(), 0);
    for _ in 1..W + 1 {
        bits.try_push(false).expect("fill");
    }
    let mut it = bits.iter();
    assert_eq!(it.next(), Some(true));
    assert_eq!(it.nth_back(1), Some(false));
    assert_eq!(it.len(), W - 2);
    assert_eq!(it.nth(usize::MAX), None);
    assert_eq!(it.next_back(), None);
    bits.try_shrink_to_exact_words().expect("exact");
    assert_eq!(bits.requested_bytes(), 2 * size_of::<usize>());
    bits.clear();
    assert_eq!(bits.requested_bytes(), 2 * size_of::<usize>());
    bits.try_shrink_request().expect("empty free");
    assert_eq!(bits.allocation_request(), None);
}

#[test]
fn byte_errors_are_narrow_and_precede_allocator_traffic() {
    use allocx_bench::HostSystem;
    use allocx_core::AllocError;
    use allocx_testkit::{GrantFault, GrantRecorder};
    use core::error::Error;

    let recorder = GrantRecorder::<_, 1>::new(HostSystem);
    recorder.inject(GrantFault::Refuse(AllocError::exhausted()));
    let length = BitVec::try_from_lsb0_bytes_in(&[], 9, &recorder).expect_err("invalid LSB0 input");
    assert!(length.source().is_some());
    assert!(matches!(length, BitBytesError::Length(error) if
        (error.expected_bytes(), error.actual_bytes()) == (2, 0)));
    let padding =
        BitVec::try_from_lsb0_bytes_in(&[0, 2], 9, &recorder).expect_err("invalid LSB0 input");
    assert!(matches!(padding, BitBytesError::NonZeroPadding));
    assert!(padding.source().is_none());
    let denied =
        BitVec::try_from_lsb0_bytes_with_policy_in(&[0, 1], 9, &recorder, ReservePolicy::exact())
            .expect_err("refused allocation");
    assert!(matches!(denied, BitBytesError::Reserve(_)));
    assert!(
        denied
            .source()
            .expect("storage cause")
            .downcast_ref::<ReserveError>()
            .is_some()
    );
    let b =
        BitVec::try_from_lsb0_bytes_with_policy_in(&[0, 1], 9, &recorder, ReservePolicy::exact())
            .expect("valid bytes");
    for size in [0, 1, 3] {
        let mut out = [0xcc; 3];
        let error = b
            .write_lsb0_bytes(&mut out[..size])
            .expect_err("wrong output length");
        assert_eq!(
            (error.expected_bytes(), error.actual_bytes()),
            (b.byte_len(), size)
        );
        assert_eq!(out, [0xcc; 3]);
    }
    drop(b);
    assert_eq!((recorder.live(), recorder.mismatches()), (0, 0));
}
