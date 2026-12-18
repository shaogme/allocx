use core::{cell::Cell, cmp::Ordering, ops::Bound, ptr::eq};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    vec::Vec,
};

use allocx_btree::{
    BPlus, BTreeMap as OrderedBTreeMap, BTreeSet as OrderedBTreeSet, Backend, Classic, Entry,
    RangeError,
};

use allocx_testkit::{FaultInjectingAllocator, ModelAllocator, ModelConfig};

type BTreeMap<K, V, A> = OrderedBTreeMap<K, V, A, Classic>;
type BTreeSet<K, A> = OrderedBTreeSet<K, A, Classic>;

fn allocator() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 131_072,
        max_alignment: 64,
        max_metadata_records: 512,
    })
    .expect("model domain")
}

#[derive(Debug)]
struct Key<'a> {
    rank: i32,
    comparisons: &'a Cell<usize>,
}

impl PartialEq for Key<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.rank == other.rank
    }
}

impl Eq for Key<'_> {}

impl PartialOrd for Key<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Key<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.comparisons.set(self.comparisons.get() + 1);
        self.rank.cmp(&other.rank)
    }
}

#[test]
fn entry_tracks_promotions_and_deletion_without_second_lookup() {
    let comparisons = Cell::new(0);
    let key = |rank| Key {
        rank,
        comparisons: &comparisons,
    };
    let mut map = BTreeMap::with_backend_in(FaultInjectingAllocator::new(allocator(), None));
    for rank in (0..16).filter(|i| *i != 7) {
        map.try_insert(key(rank), rank).expect("fill leaf");
    }
    let requests = map.allocator().requests_seen();
    let Entry::Vacant(entry) = map.try_entry(key(7)).expect("lookup") else {
        panic!("missing median")
    };
    let before = comparisons.get();
    assert_eq!(entry.into_key().rank, 7);
    assert_eq!(map.allocator().requests_seen(), requests);
    assert_eq!(before, comparisons.get());
    let Entry::Vacant(entry) = map.try_entry(key(7)).expect("lookup") else {
        panic!("missing median")
    };
    let before = comparisons.get();
    *entry.try_insert(70).expect("promote") += 1;
    assert_eq!(comparisons.get(), before);
    assert_eq!(map.get(&key(7)), Some(&71));
    let entry = map
        .try_entry(key(7))
        .expect("lookup")
        .and_modify(|v| *v += 1);
    assert_eq!(entry.key().rank, 7);
    let Entry::Occupied(mut entry) = entry else {
        panic!("internal key")
    };
    let before = comparisons.get();
    assert_eq!(entry.insert(73), 72);
    let (removed, value) = entry.remove_entry();
    assert_eq!(removed.rank, 7);
    assert_eq!(value, 73);
    assert_eq!(comparisons.get(), before);
    let Entry::Occupied(entry) = map.try_entry(key(10)).expect("lookup") else {
        panic!("stored key")
    };
    *entry.into_mut() = 99;
    let Entry::Occupied(entry) = map.try_entry(key(10)).expect("lookup") else {
        panic!("stored key")
    };
    assert_eq!(entry.remove(), 99);
    let requests = map.allocator().requests_seen();
    comparisons.set(0);
    map.retain(|k, _| k.rank % 2 == 0);
    assert_eq!(comparisons.get(), 0);
    assert_eq!(map.allocator().requests_seen(), requests);
    assert_eq!(
        map.keys().map(|k| k.rank).collect::<Vec<_>>(),
        [0, 2, 4, 6, 8, 12, 14]
    );
}

#[test]
fn mutable_ranges_keep_both_ends_live_across_internal_keys() {
    let mut map = BTreeMap::with_backend_in(allocator());
    for i in 0..48 {
        map.try_insert(i, i).expect("insert");
    }
    let mut range = map.try_range_mut(3..=40).expect("bounds");
    let first = range.next().expect("first");
    let last = range.next_back().expect("last");
    let mut slots = Vec::new();
    while let Some(pair) = range.next() {
        slots.push(pair);
        if let Some(pair) = range.next_back() {
            slots.push(pair);
        }
    }
    assert_eq!(range.next_back(), None);
    assert_eq!(range.size_hint(), (0, Some(0)));
    for (k, v) in slots.into_iter().chain([first, last]) {
        assert_eq!(*k, *v);
        *v += 100;
    }
    for (k, v) in &mut map {
        assert_eq!(*v, *k + if (3..=40).contains(k) { 100 } else { 0 });
        *v += 1;
    }
    *map.values_mut().nth_back(1).expect("penultimate") = 0;
    assert_eq!(map.get(&46), Some(&0));
    let mut view = map.try_range(7..=31).expect("view");
    assert_eq!(view.next().map(|p| *p.0), Some(7));
    assert_eq!(view.next_back().map(|p| *p.0), Some(31));
    assert_eq!(view.clone().count(), 23);
    assert_eq!(view.clone().last().map(|p| *p.0), Some(30));
    assert_eq!(view.nth_back(usize::MAX), None);
    assert_eq!(view.next(), None);
    let mut iter = map.iter_mut();
    let (_, left) = iter.next().expect("first");
    let (_, right) = iter.next_back().expect("last");
    assert_eq!(iter.count(), 46);
    *left += 1;
    *right += 1;
    assert_eq!(map.values().next(), Some(&2));
    assert_eq!(map.values().next_back(), Some(&49));
}

#[test]
fn range_bounds_keep_query_lifetimes_and_zst_slots_separate() {
    let mut map = BTreeMap::with_backend_in(allocator());
    for k in ["aa", "bb", "cc"] {
        map.try_insert(k.to_owned(), ()).expect("insert");
    }
    let mut view = {
        let low = "aa".to_owned();
        map.try_range_mut::<str, _>((Bound::Excluded(low.as_str()), Bound::Included("cc")))
            .expect("borrowed bounds")
    };
    assert_eq!(view.size_hint(), (2, Some(2)));
    let (a, va) = view.next_back().expect("cc");
    let (b, vb) = view.next().expect("bb");
    assert_eq!(view.next(), None);
    assert_eq!((a.as_str(), b.as_str()), ("cc", "bb"));
    assert_eq!((*va, *vb), ((), ()));
    assert!(map.contains_key("bb"));
    for (start, end) in [
        (Bound::Included("bb"), Bound::Excluded("bb")),
        (Bound::Excluded("bb"), Bound::Included("bb")),
    ] {
        assert_eq!(
            map.try_range_mut::<str, _>((start, end))
                .expect("empty")
                .size_hint(),
            (0, Some(0))
        );
    }
    assert_eq!(
        map.try_range_mut::<str, _>((Bound::Included("bb"), Bound::Included("bb")))
            .expect("one")
            .count(),
        1
    );
    map.clear();
    for bounds in [
        (Bound::Excluded("bb"), Bound::Excluded("bb")),
        (Bound::Included("cc"), Bound::Included("aa")),
    ] {
        assert!(matches!(
            map.try_range_mut::<str, _>(bounds),
            Err(RangeError::InvalidBounds)
        ));
    }
}

#[test]
fn extraction_preserves_progress_on_early_drop_and_callback_panic() {
    let mut map = BTreeMap::with_backend_in(allocator());
    for i in 0..56 {
        map.try_insert(i, i).expect("insert");
    }
    {
        let mut extracted = map.extract_if(|k, v| {
            *v += 10;
            *k == 7
        });
        assert_eq!(extracted.next(), Some((7, 17)));
        assert_eq!(extracted.size_hint(), (0, Some(48)));
    }
    assert_eq!(map.get(&8), Some(&8));
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            map.retain(|k, v| {
                *v += 1;
                assert_ne!(*k, 24, "callback");
                *k % 2 == 1
            })
        }))
        .is_err()
    );
    assert_eq!(map.get(&22), None);
    assert_eq!(map.get(&23), Some(&24));
    assert_eq!(map.get(&24), Some(&25));
    assert_eq!(map.get(&25), Some(&25));
    map.try_insert(7, 7).expect("still usable");
    let expected = map.iter().map(|(k, v)| (*k, *v)).collect::<Vec<_>>();
    assert!(map.extract_if(|_, _| true).eq(expected));
    assert!(map.is_empty());
}

#[test]
fn set_projection_and_algebra_preserve_the_left_representative_across_domains() {
    let calls = Cell::new(0);
    let domain = allocator();
    let mut left = BTreeSet::with_backend_in(&domain);
    let mut right = BTreeSet::with_backend_in(allocator());
    for i in 0..32 {
        left.try_insert(Key {
            rank: i,
            comparisons: &calls,
        })
        .expect("left");
        right
            .try_insert(Key {
                rank: i,
                comparisons: &calls,
            })
            .expect("right");
    }
    assert_eq!(left, right);
    assert!(left.is_subset(&right));
    assert!(!left.is_disjoint(&right));
    for operation in [left.union(&right), left.intersection(&right)] {
        assert!(operation.zip(&left).all(|(item, stored)| eq(item, stored)));
    }
    let mut range = left.try_range(..).expect("full");
    range.next();
    range.next_back();
    assert_eq!(range.clone().count(), 30);
    assert_eq!(range.last().map(|key| key.rank), Some(30));
    let mut owned = left.into_iter();
    assert_eq!(owned.next_back().map(|key| key.rank), Some(31));
    assert_eq!(owned.next().map(|key| key.rank), Some(0));
    assert_eq!(owned.len(), 30);
    drop(owned);
    assert_eq!(right.extract_if(|_| true).count(), 32);
    assert!(right.is_empty());
}

#[test]
fn leaf_runs_and_separator_skips_match_all_bound_kinds() {
    use std::collections::{BTreeMap as Oracle, BTreeSet as OracleSet};
    let mut map = BTreeMap::with_backend_in(allocator());
    let mut set = BTreeSet::with_backend_in(allocator());
    let mut oracle = Oracle::new();
    let mut oracle_set = OracleSet::new();
    let count = if cfg!(miri) { 18 } else { 280 };
    for k in (0..count).map(|i| i * 2) {
        map.try_insert(k, k + 1).expect("insert");
        set.try_insert(k).expect("insert");
        oracle.insert(k, k + 1);
        oracle_set.insert(k);
        let singleton = map.try_range(k..=k).expect("single");
        assert_eq!(singleton.size_hint(), (1, Some(1)));
    }
    let mut bounds = vec![Bound::Unbounded];
    let points: &[i32] = if cfg!(miri) {
        &[0, 14, 15, 37]
    } else {
        &[
            -1, 0, 1, 12, 13, 14, 15, 16, 28, 30, 32, 125, 126, 127, 128, 254, 255, 256, 510, 558,
            559, 560,
        ]
    };
    for &k in points {
        bounds.extend([Bound::Included(k), Bound::Excluded(k)]);
    }
    for &start in &bounds {
        for &end in &bounds {
            let invalid = match (start, end) {
                (Bound::Unbounded, _) | (_, Bound::Unbounded) => false,
                (Bound::Excluded(a), Bound::Excluded(b)) => a >= b,
                (
                    Bound::Included(a) | Bound::Excluded(a),
                    Bound::Included(b) | Bound::Excluded(b),
                ) => a > b,
            };
            let view = map.try_range((start, end));
            let projection = set.try_range((start, end));
            if invalid {
                assert!(matches!(view, Err(RangeError::InvalidBounds)));
                assert!(matches!(projection, Err(RangeError::InvalidBounds)));
                continue;
            }
            let mut it = view.expect("valid");
            let mut set_it = projection.expect("valid");
            let mut reference = oracle.range((start, end));
            let mut expected_set = oracle_set.range((start, end));
            let mut remaining = reference.clone().count();
            let mut turn = 0;
            loop {
                let (lo, hi) = it.size_hint();
                assert!(lo <= remaining && hi.is_none_or(|n| n >= remaining));
                assert_eq!(set_it.size_hint(), (lo, hi));
                if remaining <= 1 {
                    assert_eq!((lo, hi), (remaining, Some(remaining)));
                }
                let skip = [0, 1, 6, 7, 8, 15, 16, 23][turn % 8];
                if turn % 2 == 0 {
                    assert_eq!(it.nth(skip), reference.nth(skip));
                    assert_eq!(set_it.nth(skip), expected_set.nth(skip));
                } else {
                    assert_eq!(it.nth_back(skip), reference.nth_back(skip));
                    assert_eq!(set_it.nth_back(skip), expected_set.nth_back(skip));
                }
                if remaining <= skip {
                    break;
                }
                remaining -= skip + 1;
                turn += 1;
            }
            assert_eq!(it.next_back(), None);
            assert_eq!(it.next(), None);
            assert_eq!(set_it.next_back(), None);
            assert_eq!(set_it.next(), None);
        }
    }
    for i in 0..=count as usize {
        let mut it = map.iter();
        assert_eq!(it.nth(i), oracle.iter().nth(i));
        assert_eq!(it.len(), (count as usize).saturating_sub(i + 1));
        assert_eq!(it.nth_back(usize::MAX), None);
        assert_eq!(it.len(), 0);
        assert_eq!(it.next(), None);
    }
}

fn check_shared_fold_clipping<B: Backend>() {
    let sizes: &[usize] = if cfg!(miri) {
        &[0, 16]
    } else {
        &[0, 1, 15, 16, 64, 65, 136, 257]
    };
    for &len in sizes {
        let mut map: OrderedBTreeMap<_, _, _, B> = OrderedBTreeMap::with_backend_in(allocator());
        let mut set: OrderedBTreeSet<_, _, B> = OrderedBTreeSet::with_backend_in(allocator());
        for i in 0..len {
            map.try_insert(i, i + 1).expect("ascending");
            set.try_insert(i * 73 % len).expect("permuted");
        }
        for start in 0..=len {
            let left = len - start;
            for trim in [0, 1, 7, 8, 15, 16, left.saturating_sub(1), left] {
                if trim > left {
                    continue;
                }
                let end = len - trim;
                let mut pairs = map.iter();
                let mut keys = set.iter();
                if start != 0 {
                    pairs.nth(start - 1);
                    keys.nth(start - 1);
                }
                if trim != 0 {
                    pairs.nth_back(trim - 1);
                    keys.nth_back(trim - 1);
                }
                let mut expected = pairs.clone();
                let visited = pairs.fold(start, |index, pair| {
                    assert_eq!(expected.next(), Some(pair));
                    assert_eq!((*pair.0, *pair.1), (index, index + 1));
                    index + 1
                });
                assert_eq!(visited, end);
                assert_eq!(expected.next(), None);
                assert_eq!(
                    keys.fold(start, |index, &key| {
                        assert_eq!(key, index);
                        index + 1
                    }),
                    end
                );
            }
        }
    }
}

#[test]
fn shared_folds_clip_leaf_runs_after_skips_from_both_ends() {
    check_shared_fold_clipping::<Classic>();
    check_shared_fold_clipping::<BPlus>();
}

fn check_shared_fold_unwind<B: Backend>() {
    #[derive(Debug)]
    struct Tracked<'a>(&'a Cell<usize>);

    impl Drop for Tracked<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    let drops = Cell::new(0);
    let mut map: OrderedBTreeMap<_, _, _, B> = OrderedBTreeMap::with_backend_in(allocator());
    for key in 0..136 {
        map.try_insert(key, Tracked(&drops)).expect("insert");
    }
    for stop in [7, 8, 31, 32, 63, 64] {
        let mut it = map.iter();
        it.next_back();
        it.next();
        let mut seen = Vec::new();
        let result = catch_unwind(AssertUnwindSafe(|| {
            it.fold(1, |index, (&key, value)| {
                seen.push((key, value));
                assert_ne!(key, stop, "callback");
                index + 1
            })
        }));
        assert!(result.is_err());
        assert!(seen.iter().map(|pair| pair.0).eq(1..=stop));
        for (key, value) in seen {
            assert!(eq(value, map.get(&key).expect("stored value")));
        }
        assert_eq!(drops.get(), 0);
        assert!(map.keys().copied().eq(0..136));
    }
    drop(map);
    assert_eq!(drops.get(), 136);
}

#[test]
fn shared_fold_unwind_leaves_pairs_owned_by_the_map() {
    check_shared_fold_unwind::<Classic>();
    check_shared_fold_unwind::<BPlus>();
}

#[test]
fn skipped_mutable_runs_never_reborrow_an_issued_slot() {
    #[derive(Debug)]
    #[repr(align(64))]
    struct Aligned(i32);
    let mut map = BTreeMap::with_backend_in(allocator());
    for k in 0..160 {
        map.try_insert(k, Aligned(k)).expect("insert");
    }
    let mut range = map.try_range_mut(6..=153).expect("bounds");
    let mut borrowed = Vec::new();
    struct Step {
        back: bool,
        skip: usize,
        expected: i32,
    }
    for Step {
        back,
        skip,
        expected,
    } in [
        Step {
            back: false,
            skip: 1,
            expected: 7,
        },
        Step {
            back: true,
            skip: 2,
            expected: 151,
        },
        Step {
            back: false,
            skip: 55,
            expected: 63,
        },
        Step {
            back: true,
            skip: 23,
            expected: 127,
        },
        Step {
            back: true,
            skip: 46,
            expected: 80,
        },
        Step {
            back: false,
            skip: 7,
            expected: 71,
        },
        Step {
            back: false,
            skip: 7,
            expected: 79,
        },
    ] {
        let (k, v) = if back {
            range.nth_back(skip)
        } else {
            range.nth(skip)
        }
        .expect("available");
        assert_eq!(*k, expected);
        borrowed.push(v);
    }
    assert!(range.next().is_none());
    assert!(range.nth_back(usize::MAX).is_none());
    for v in borrowed {
        v.0 += 1;
    }
    let mut iter = map.iter_mut();
    let (_, left) = iter.nth(7).expect("first separator");
    let (_, right) = iter.nth_back(8).expect("last separator");
    let (_, middle) = iter.nth(55).expect("upper separator");
    assert_eq!(iter.len(), 87);
    assert!(iter.nth(usize::MAX).is_none());
    assert!(iter.next_back().is_none());
    assert_eq!(left.0, 8);
    assert_eq!(middle.0, 64);
    assert_eq!(right.0, 152);
    left.0 += 1;
    right.0 += 1;
    middle.0 += 1;
    assert_eq!(map.get(&63).expect("stored").0, 65);
}

// A deliberately bad comparator can choose structurally reversed gaps even
// though comparing the two query bounds in isolation reports a valid range.
#[test]
fn inconsistent_comparison_cannot_cross_a_mutable_cursor() {
    #[derive(Debug, Eq, PartialEq)]
    struct Bad(i32);
    impl PartialOrd for Bad {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for Bad {
        fn cmp(&self, other: &Self) -> Ordering {
            match (self.0, other.0) {
                (0.., -2) => Ordering::Less,
                (0.., -1) => Ordering::Greater,
                _ => self.0.cmp(&other.0),
            }
        }
    }
    let mut map = BTreeMap::with_backend_in(allocator());
    for i in 0..48 {
        map.try_insert(Bad(i), i).expect("insert");
    }
    let mut view = map
        .try_range_mut(Bad(-2)..=Bad(-1))
        .expect("valid query bounds");
    assert_eq!(view.size_hint(), (0, Some(0)));
    assert!(view.next().is_none());
    assert!(view.next_back().is_none());
    assert!(view.nth(usize::MAX).is_none());
    assert!(map.values().copied().eq(0..48));
}

#[test]
fn every_fallible_comparison_precedes_the_first_structural_edit() {
    #[derive(Debug)]
    struct Checked<'a>(u32, &'a Cell<usize>);
    impl PartialEq for Checked<'_> {
        fn eq(&self, other: &Self) -> bool {
            self.0 == other.0
        }
    }
    impl Eq for Checked<'_> {}
    impl PartialOrd for Checked<'_> {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for Checked<'_> {
        fn cmp(&self, other: &Self) -> Ordering {
            let left = self.1.get();
            assert!(left != 0, "injected comparison panic");
            self.1.set(left - 1);
            self.0.cmp(&other.0)
        }
    }
    let remaining = Cell::new(usize::MAX);
    let key = |n| Checked(n, &remaining);
    let mut map = BTreeMap::with_backend_in(FaultInjectingAllocator::new(allocator(), None));
    let n = if cfg!(miri) { 15 } else { 135 };
    for k in 0..n {
        map.try_insert(key(k), k).expect("build");
    }
    let requests = map.allocator().requests_seen();
    for op in 0..3 {
        let k = if op == 0 { n } else { n / 2 };
        remaining.set(usize::MAX);
        let _ = map.get(&key(k));
        let count = usize::MAX - remaining.get();
        for limit in 0..count {
            remaining.set(limit);
            let failure = catch_unwind(AssertUnwindSafe(|| match op {
                0 | 1 => {
                    let _ = map.try_insert(key(k), 999);
                }
                _ => {
                    let _ = map.remove_entry(&key(k));
                }
            }));
            assert!(failure.is_err());
            assert_eq!(map.allocator().requests_seen(), requests);
            assert!(
                map.iter()
                    .map(|(k, v)| (k.0, *v))
                    .eq((0..n).map(|i| (i, i)))
            );
        }
    }
}

#[test]
fn clear_skips_only_columns_without_drop_glue() {
    #[derive(Debug)]
    struct Payload<'a>(&'a Cell<usize>);
    impl Drop for Payload<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }
    let drops = Cell::new(0);
    let mut map = BTreeMap::with_backend_in(allocator());
    for i in 0..48 {
        map.try_insert(i, Payload(&drops)).expect("insert");
    }
    map.clear();
    assert_eq!(drops.get(), 48);
    let mut keys = BTreeMap::with_backend_in(allocator());
    for key in 0..48 {
        keys.try_insert(key.to_string(), ())
            .expect("key owns a string");
    }
    keys.clear();
    assert!(keys.is_empty());
}
