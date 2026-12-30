use allocx_bitvec::{BitRangeError, BitVec, GrantPolicy, Growth, ReservePolicy};
use allocx_core::{AllocError, Release, TryExtend, TryFromIterIn};
use allocx_testkit::{GrantFault, GrantRecorder, ModelAllocator, ModelConfig};
use core::{cell::Cell, iter::from_fn};
use std::panic::{AssertUnwindSafe, catch_unwind};

const W: usize = usize::BITS as usize;

struct Hints<I> {
    inner: I,
    calls: Cell<usize>,
    hints: Cell<usize>,
}

impl<I: Iterator> Iterator for Hints<I> {
    type Item = I::Item;

    fn next(&mut self) -> Option<Self::Item> {
        self.calls.set(self.calls.get() + 1);
        self.inner.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.hints.set(self.hints.get() + 1);
        (usize::MAX, Some(usize::MAX))
    }
}

fn domain() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 8192,
        max_alignment: 64,
        max_metadata_records: 16,
    })
    .expect("test region")
}

fn residues() -> Vec<usize> {
    if cfg!(miri) {
        vec![0, 1, W - 1]
    } else {
        (0..W).collect()
    }
}

fn same<A: Release>(bits: &BitVec<A>, values: &[bool]) {
    assert_eq!(bits.len(), values.len());
    let mut bytes = vec![0; values.len().div_ceil(8)];
    for (i, &v) in values.iter().enumerate() {
        bytes[i / 8] |= u8::from(v) << (i % 8);
    }
    let mut encoded = vec![0xfe; bytes.len()];
    bits.write_lsb0_bytes(&mut encoded).expect("exact bytes");
    assert_eq!(encoded, bytes);
    assert_eq!(bits.count_ones(), values.iter().filter(|&&v| v).count());
}

#[test]
fn aligned_and_shifted_borrowed_copy_include_zero_carries() {
    let a = domain();
    let offsets = residues();
    for &dest in &offsets {
        let original: Vec<_> = (0..W + dest).map(|i| i % 3 == 2).collect();
        let mut bits = BitVec::try_from_iter_in(original.iter().copied(), &a)
            .ok()
            .expect("base");
        for &tail in &offsets {
            let n = W + tail;
            for pattern in [0, 1, 2, 3] {
                let src: Vec<_> = (0..n)
                    .map(|i| match pattern {
                        0 => false,
                        1 => true,
                        2 => i == n - 1,
                        _ => i == 0,
                    })
                    .collect();
                let other = BitVec::try_from_iter_in(src.iter().copied(), &a)
                    .ok()
                    .expect("src");
                bits.try_extend_bits_from(&other, ReservePolicy::exact())
                    .expect("borrowed");
                let mut expected = original.clone();
                expected.extend_from_slice(&src);
                same(&bits, &expected);
                bits.truncate_bits(original.len());
            }
        }
    }
}

#[test]
fn self_append_only_reads_the_original_range() {
    let a = domain();
    let offsets = residues();
    for &dest in &offsets {
        let original: Vec<_> = (0..2 * W + dest).map(|i| (i ^ (i >> 2)) % 7 < 3).collect();
        let n = original.len();
        let mut bits = BitVec::try_from_iter_in(original.iter().copied(), &a)
            .ok()
            .expect("base");
        for &start in &offsets {
            for range in [
                start..start,
                start..start + 1,
                start..start + W,
                start..n,
                n - start..n,
            ] {
                bits.try_extend_from_within(range.clone(), ReservePolicy::exact())
                    .expect("self append");
                let mut expected = original.clone();
                expected.extend_from_within(range);
                same(&bits, &expected);
                bits.truncate_bits(n);
            }
        }
    }
}

#[test]
fn borrowed_and_self_append_refusal_keep_the_live_receipt() {
    let a = domain();
    let recorder = GrantRecorder::<_, 1>::new(&a);
    let other = BitVec::try_from_elem_in(2 * W, true, &a).expect("input");
    let empty = BitVec::new_in(&a);
    for offset in [0, 1, W - 1] {
        let n = W + offset;
        let mut bits =
            BitVec::try_from_elem_with_policy_in(n, false, &recorder, ReservePolicy::exact())
                .expect("live");
        bits.replace_bit(n - 1, true).expect("last");
        let original = bits.iter().collect::<Vec<_>>();
        let request = bits.allocation_request();
        let grant = bits.granted_bytes();
        let generation = recorder.generation();
        let resizes = recorder.resizes();
        let error = AllocError::exhausted();
        recorder.inject(GrantFault::Refuse(error));
        bits.try_extend_bits_from(&empty, ReservePolicy::exact())
            .expect("empty");
        bits.try_extend_from_within(n..n, ReservePolicy::exact())
            .expect("empty range");
        let invalid_start = n + 1;
        for range in [invalid_start..n, 0..usize::MAX] {
            assert!(matches!(
                bits.try_extend_from_within(range, ReservePolicy::exact()),
                Err(BitRangeError::Bounds { .. })
            ));
        }
        assert_eq!(
            bits.try_extend_bits_from(&other, ReservePolicy::exact()),
            Err(error.into())
        );
        recorder.inject(GrantFault::Refuse(error));
        assert_eq!(
            bits.try_extend_from_within(0..n, ReservePolicy::exact()),
            Err(BitRangeError::Reserve(error.into()))
        );
        same(&bits, &original);
        assert!(other.all());
        assert_eq!(bits.allocation_request(), request);
        assert_eq!(bits.granted_bytes(), grant);
        assert_eq!(recorder.generation(), generation);
        assert_eq!(recorder.resizes(), resizes + 2);
        drop(bits);
        // Release checks all three fields of the original receipt, including its pointer.
        assert_eq!((recorder.live(), recorder.mismatches()), (0, 0));
    }
}

#[test]
fn explicit_preflight_does_not_poll_and_implicit_hint_is_not_an_invoice() {
    let a = domain();
    let recorder = GrantRecorder::<_, 1>::new(&a);
    let mut liar = Hints {
        inner: [true, false].into_iter(),
        calls: Cell::new(0),
        hints: Cell::new(0),
    };
    let bits = BitVec::try_from_iter_in(&mut liar, &recorder)
        .ok()
        .expect("ignore untrusted hint");
    assert_eq!((liar.calls.get(), liar.hints.get()), (3, 0));
    same(&bits, &[true, false]);
    drop(bits);
    recorder.inject(GrantFault::Refuse(AllocError::exhausted()));
    let mut input = Hints {
        inner: [false, true].into_iter(),
        calls: Cell::new(0),
        hints: Cell::new(0),
    };
    let e = BitVec::try_from_iter_with_reserve_in(&mut input, 1, ReservePolicy::exact(), &recorder)
        .expect_err("explicit preflight")
        .into_parts();
    assert_eq!(e.failed, None);
    assert!(e.partial.is_empty());
    assert_eq!(e.remaining.calls.get(), 0);
    recorder.inject(GrantFault::Refuse(AllocError::exhausted()));
    let empty = BitVec::try_from_iter_in([], &recorder)
        .ok()
        .expect("no issuance");
    assert_eq!(empty.allocation_request(), None);
    let e = BitVec::try_from_iter_in(&mut input, &recorder)
        .expect_err("first real item")
        .into_parts();
    assert_eq!(e.failed, Some(false));
    assert!(e.partial.is_empty());
    assert_eq!(e.remaining.calls.get(), 1);
    assert_eq!(e.remaining.next(), Some(true));
    assert_eq!(recorder.live(), 0);
}

#[test]
fn explicit_ceiling_applies_to_every_stream_renewal() {
    let a = domain();
    let policy = ReservePolicy::new(
        Growth::Minimum,
        GrantPolicy::Bounded {
            max_bytes: size_of::<usize>(),
        },
    );
    let mut input = Hints {
        inner: (0..W + 3).map(|i| i % 2 == 0),
        calls: Cell::new(0),
        hints: Cell::new(0),
    };
    let parts = BitVec::try_from_iter_with_reserve_in(&mut input, W, policy, &a)
        .expect_err("word limit")
        .into_parts();
    assert_eq!(parts.partial.len(), W);
    assert_eq!(parts.failed, Some(true));
    assert_eq!(parts.remaining.calls.get(), W + 1);
    assert!(parts.remaining.eq([false, true]));
}

#[test]
fn try_extend_publishes_each_returned_bit_even_if_next_unwinds() {
    let a = domain();
    for prefix in [0, 1, W - 1, W] {
        let mut bits = BitVec::try_from_elem_in(prefix, true, &a).expect("base");
        let positions: Vec<_> = if cfg!(miri) {
            vec![0, 1, W - 1, W, W + 1]
        } else {
            (0..=2 * W + 1).collect()
        };
        for returned in positions {
            let mut polls = 0;
            let mut stream = from_fn(|| {
                let n = polls;
                polls += 1;
                assert_ne!(n, returned, "injected panic");
                Some(n % 3 == 2)
            });
            assert!(catch_unwind(AssertUnwindSafe(|| bits.try_extend(&mut stream))).is_err());
            assert_eq!(polls, returned + 1);
            let mut expected = vec![true; prefix];
            expected.extend((0..returned).map(|i| i % 3 == 2));
            same(&bits, &expected);
            bits.truncate_bits(prefix);
        }
    }
}

#[test]
fn first_none_stops_without_probing_non_fused_stream_or_requesting_storage() {
    let a = domain();
    let mut bits = BitVec::new_in(&a);
    for n in [0, 1, W - 1, W, W + 1] {
        let mut count = 0;
        let mut source = from_fn(|| {
            count += 1;
            match count {
                i if i <= n => Some(i % 3 == 0),
                i if i == n + 1 => None,
                _ => Some(true),
            }
        });
        bits.try_extend(&mut source).expect("first segment");
        assert_eq!(bits.len(), n);
        assert_eq!(source.next(), Some(true));
        assert_eq!(count, n + 2);
        bits.clear();
    }
}

#[test]
fn borrowed_copy_inside_existing_authority_never_reissues_or_rechecks_its_ceiling() {
    let a = domain();
    let recorder = GrantRecorder::<_, 1>::new(&a);
    let restrictive = ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 0 });
    let other = BitVec::try_from_elem_in(W + 1, true, &a).expect("source");
    for offset in [0, 1, W - 1] {
        let mut bits = BitVec::try_with_capacity_bits_in(4 * W, &recorder).expect("reserve");
        bits.try_resize_bits(W + offset, false, restrictive)
            .expect("uses reserved space");
        let generation = recorder.generation();
        let resizes = recorder.resizes();
        recorder.inject(GrantFault::Refuse(AllocError::exhausted()));
        bits.try_extend_bits_from(&other, restrictive)
            .expect("fits without consulting policy or allocator");
        assert_eq!(bits.count_ones(), W + 1);
        assert_eq!(recorder.generation(), generation);
        assert_eq!(recorder.resizes(), resizes);
        assert_eq!(
            bits.try_reserve_bits(4 * W),
            Err(AllocError::exhausted().into())
        );
        drop(bits);
        assert_eq!((recorder.live(), recorder.mismatches()), (0, 0));
    }
}

#[test]
fn mixed_trace_matches_bool_vector_after_each_commit() {
    let a = domain();
    let policy = ReservePolicy::known();
    let mut bits = BitVec::new_in(&a);
    let mut expected = Vec::new();
    let mut state = 0x7e31_81a5u32;
    for _ in 0..if cfg!(miri) { 55 } else { 1800 } {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let len = expected.len();
        let pos = ((state >> 4) as usize) % (len + 1);
        let n = ((state >> 6) as usize) % (3 * W + 1);
        let flag = state >> 31 != 0;
        match state % 13 {
            0 | 1 => {
                bits.try_push(flag).expect("push");
                expected.push(flag);
            }
            2 => assert_eq!(bits.pop(), expected.pop()),
            3 => {
                bits.try_resize_bits(n, flag, policy).expect("resize");
                expected.resize(n, flag);
            }
            4 => {
                bits.truncate_bits(pos);
                expected.truncate(pos);
            }
            5 => {
                bits.invert();
                for v in &mut expected {
                    *v = !*v;
                }
            }
            6 => {
                bits.clear();
                expected.clear();
            }
            7..=9 => {
                let end = pos + (len - pos).min(n);
                bits.try_extend_from_within(pos..end, policy).expect("copy");
                expected.extend_from_within(pos..end);
            }
            10 => {
                let end = len + 1;
                assert_eq!(
                    bits.try_extend_from_within(pos..end, policy),
                    Err(BitRangeError::Bounds {
                        start: pos,
                        end,
                        len
                    })
                );
            }
            _ => {
                let pattern = |i: usize| (i % 7 == n % 7) != flag;
                let rhs = BitVec::try_from_iter_in((0..len).map(pattern), &a)
                    .ok()
                    .expect("mask");
                if state & 1 == 0 {
                    bits.and_not_assign(&rhs).expect("same universe");
                    for (i, bit) in expected.iter_mut().enumerate() {
                        *bit &= !pattern(i);
                    }
                } else {
                    bits.xor_assign(&rhs).expect("same universe");
                    for (i, bit) in expected.iter_mut().enumerate() {
                        *bit ^= pattern(i);
                    }
                }
            }
        }
        same(&bits, &expected);
    }
}
