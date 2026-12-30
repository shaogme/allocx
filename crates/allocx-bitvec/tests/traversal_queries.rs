use allocx_bitvec::{BitVec, ReservePolicy};
use allocx_core::TryFromIterIn;
use allocx_testkit::{ModelAllocator, ModelConfig};
use core::iter::FusedIterator;
use std::collections::VecDeque;

const WIDTH: usize = usize::BITS as usize;

fn model() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 8192,
        max_alignment: 64,
        max_metadata_records: 16,
    })
    .expect("test region")
}

fn bits<'a>(xs: &[bool], alloc: &'a ModelAllocator) -> BitVec<&'a ModelAllocator> {
    BitVec::try_from_iter_in(xs.iter().copied(), alloc)
        .ok()
        .expect("bits fit test region")
}

fn assert_fused<I: FusedIterator>(_: &I) {}

#[test]
fn window_fold_count_last_and_constant_distance_skips() {
    let a = model();
    let oracle: Vec<_> = (0..2 * WIDTH + 3)
        .map(|i| (i ^ (i >> 1)) % 5 <= 1)
        .collect();
    let table = bits(&oracle, &a);
    assert_fused(&table.iter());
    let ends: Vec<_> = if cfg!(miri) {
        vec![0, 1, WIDTH - 1, WIDTH, WIDTH + 1, oracle.len()]
    } else {
        (0..=oracle.len()).collect()
    };
    for &lo in &ends {
        for &hi in ends.iter().filter(|&&hi| hi >= lo) {
            let mut it = table.iter();
            if lo != 0 {
                assert_eq!(it.nth(lo - 1), Some(oracle[lo - 1]));
            }
            if hi < oracle.len() {
                assert_eq!(it.nth_back(oracle.len() - hi - 1), Some(oracle[hi]));
            }
            let remainder = &oracle[lo..hi];
            assert_eq!(it.len(), hi - lo);
            assert_eq!(it.size_hint(), (hi - lo, Some(hi - lo)));
            assert_eq!(it.clone().count(), hi - lo);
            assert_eq!(it.clone().last(), remainder.last().copied());
            let folded = it.clone().fold(Vec::new(), |mut seen, bit| {
                seen.push(bit);
                seen
            });
            assert_eq!(folded, remainder);
            assert!(it.clone().nth(usize::MAX).is_none());
            assert!(it.nth_back(usize::MAX).is_none());
            assert!(it.next().is_none() && it.next_back().is_none());
        }
    }
}

#[test]
fn ones_mix_both_ends_with_clones_bounds_and_empty_words() {
    let a = model();
    let n = 5 * WIDTH + 1;
    for pattern in 0..5 {
        let oracle: Vec<_> = (0..n)
            .map(|i| match pattern {
                0 => false,
                1 => true,
                2 => i % (2 * WIDTH) == WIDTH - 1,
                3 => i / WIDTH == 2,
                _ => i % 7 < 3,
            })
            .collect();
        let table = bits(&oracle, &a);
        assert_fused(&table.ones());
        let indices: VecDeque<_> = (0..n).filter(|&i| oracle[i]).collect();
        for order in 0..4 {
            let mut it = table.ones();
            let mut expected = indices.clone();
            for i in 0..=indices.len() {
                let (lower, upper) = it.size_hint();
                assert!(lower <= expected.len() && upper.is_some_and(|n| n >= expected.len()));
                if !cfg!(miri) || i % WIDTH == 0 {
                    assert_eq!(it.clone().count(), expected.len());
                    assert_eq!(it.clone().last(), expected.back().copied());
                    assert!(it.clone().eq(expected.iter().copied()));
                    assert!(it.clone().rev().eq(expected.iter().rev().copied()));
                }
                if order == 0 || (order == 2 && i % 2 == 0) || (order == 3 && i % 5 < 3) {
                    assert_eq!(it.next(), expected.pop_front());
                } else {
                    assert_eq!(it.next_back(), expected.pop_back());
                }
            }
            assert_eq!(it.size_hint(), (0, Some(0)));
            assert!(it.next_back().is_none() && it.next().is_none());
        }
    }
}

#[test]
fn bidirectional_ones_skips_track_the_remaining_window() {
    let a = model();
    let oracle: Vec<_> = (0..4 * WIDTH + 1).map(|i| i % 11 < 4).collect();
    let table = bits(&oracle, &a);
    let ids: Vec<_> = (0..oracle.len()).filter(|&i| oracle[i]).collect();
    for seed in 0u32..8 {
        let mut state = seed;
        let mut it = table.ones();
        let mut expected = ids.iter().copied();
        while expected.len() != 0 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let skip = ((state >> 8) % 7) as usize;
            if state & 1 == 0 {
                assert_eq!(it.nth(skip), expected.nth(skip));
            } else {
                assert_eq!(it.nth_back(skip), expected.nth_back(skip));
            }
            assert!(it.clone().eq(expected.clone()));
        }
        assert_eq!(it.clone().nth_back(usize::MAX), None);
        assert_eq!(it.nth(usize::MAX), None);
        assert_eq!(it.next_back(), None);
    }
}

#[test]
fn equal_universe_queries_and_mutations_follow_the_bool_oracle() {
    let a = model();
    let b = model();
    for n in [0, 1, 7, 8, 9, WIDTH - 1, WIDTH, WIDTH + 1, 2 * WIDTH + 1] {
        for pass in 0..5 {
            let xs: Vec<_> = (0..n)
                .map(|i| match pass {
                    0 => false,
                    1 => true,
                    2 => i == 0,
                    3 => i + 1 == n,
                    _ => i % 7 < 2,
                })
                .collect();
            let ys: Vec<_> = (0..n).map(|i| pass == 3 || i % 11 == 0).collect();
            let mut left = bits(&xs, &a);
            let right = bits(&ys, &b);
            let hit = xs.iter().zip(&ys).any(|(&x, &y)| x && y);
            let subset = xs.iter().zip(&ys).all(|(&x, &y)| !x || y);
            assert_eq!(left.intersects(&right), Ok(hit));
            assert_eq!(left.is_disjoint(&right), Ok(!hit));
            assert_eq!(left.is_subset(&right), Ok(subset));
            assert_eq!(left.first_one(), xs.iter().position(|&v| v));
            assert_eq!(left.last_one(), xs.iter().rposition(|&v| v));
            assert_eq!(left.count_zeros(), xs.iter().filter(|&&v| !v).count());
            assert_eq!(left.all(), xs.iter().all(|&x| x));
            assert_eq!(left.any(), xs.iter().any(|&x| x));
            left.and_not_assign(&right).expect("equal lengths");
            let result: Vec<_> = xs.iter().zip(&ys).map(|(&x, &y)| x && !y).collect();
            assert!(left.iter().eq(result.iter().copied()));
            for (i, &v) in result.iter().enumerate() {
                assert_eq!(left.toggle(i), Ok(!v));
                left.set(i, v).expect("logical index");
                assert_eq!(left.get(i), Some(v));
            }
            let mismatch = BitVec::try_from_elem_in(n + 1, true, &b).expect("model space");
            let fail = left.intersects(&mismatch).expect_err("unequal lengths");
            assert_eq!((fail.left_len(), fail.right_len()), (n, n + 1));
            assert_eq!(left.is_disjoint(&mismatch), Err(fail));
            assert_eq!(left.is_subset(&mismatch), Err(fail));
            assert_eq!(left.and_not_assign(&mismatch), Err(fail));
            for idx in [n, usize::MAX] {
                let oob = left.toggle(idx).expect_err("outside logical range");
                assert_eq!((oob.index(), oob.bit_len()), (idx, n));
                assert_eq!(left.set(idx, true), Err(oob));
            }
            assert!(left.iter().eq(result.iter().copied()));
        }
    }
}

#[test]
fn debug_is_bounded_for_large_iterator_windows() {
    let a = model();
    let table = BitVec::try_from_elem_in(8191, true, &a).expect("model space");
    let mut it = table.iter();
    it.nth(17);
    let mut ones = table.ones();
    ones.next_back();
    assert!(format!("{it:?}").len() < 128);
    assert!(format!("{ones:?}").len() < 192);
}

#[test]
fn logical_boundary_never_publishes_padding_or_uninitialized_spare_words() {
    let a = model();
    let mut v =
        BitVec::try_with_capacity_bits_with_policy_in(3 * WIDTH, &a, ReservePolicy::exact())
            .expect("three words");
    let capacity = v.usable_capacity_bits();
    let original_request = v.allocation_request();
    let mut oracle = Vec::new();
    for i in 0..capacity {
        for invalid in [i, i + 1, capacity, usize::MAX] {
            assert_eq!(v.get(invalid), None);
            assert_eq!(
                v.replace_bit(invalid, true)
                    .expect_err("invalid index")
                    .index(),
                invalid
            );
        }
        let bit = i % 3 == 0;
        assert_eq!(v.try_push_reserved(bit), Ok(()));
        oracle.push(bit);
        assert_eq!(v.get(i), Some(bit));
        assert_eq!(v.replace_bit(i, !bit), Ok(bit));
        assert_eq!(v.get(i), Some(!bit));
        assert_eq!(v.replace_bit(i, bit), Ok(!bit));
        assert_eq!(v.allocation_request(), original_request);
        assert_eq!(v.len(), i + 1);
    }
    assert_eq!(v.try_push_reserved(false), Err(false));
    assert_eq!(v.try_push_reserved(true), Err(true));
    assert_eq!(v.get(capacity), None);
    assert_eq!(v.get(usize::MAX), None);
    assert!(v.iter().eq(oracle.iter().copied()));
}

#[test]
fn count_paths_agree_across_the_threshold_and_consumed_ends() {
    let a = model();
    for n in [
        0,
        1,
        WIDTH,
        8 * WIDTH,
        8 * WIDTH + 1,
        9 * WIDTH,
        10 * WIDTH + 1,
    ] {
        for pattern in 0..5 {
            let oracle: Vec<_> = (0..n)
                .map(|i| match pattern {
                    0 => false,
                    1 => true,
                    2 => i % WIDTH == 0,
                    3 => i % (WIDTH + 1) == 0,
                    _ => i % 7 < 3,
                })
                .collect();
            let table = bits(&oracle, &a);
            let mut it = table.ones();
            let mut expected = oracle.iter().filter(|&&bit| bit).count();
            assert_eq!(it.clone().count(), expected);
            for i in 0..expected {
                if i % 3 == 0 {
                    assert!(it.next_back().is_some());
                } else {
                    assert!(it.next().is_some());
                }
                expected -= 1;
                assert_eq!(it.clone().count(), expected);
            }
            assert_eq!(it.count(), 0);
        }
    }
}
