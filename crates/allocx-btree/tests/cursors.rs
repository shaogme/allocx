use core::{cell::Cell, cmp::Ordering, ops::Bound, ptr::eq};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    vec::Vec,
};

use allocx_btree::{BTreeMap, BTreeSet, Entry, RangeError};
use allocx_testkit::{FaultInjectingAllocator, ModelAllocator, ModelConfig};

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
    let mut map = BTreeMap::new_in(FaultInjectingAllocator::new(allocator(), None));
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
    let mut map = BTreeMap::new_in(allocator());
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
    let mut map = BTreeMap::new_in(allocator());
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
    let mut map = BTreeMap::new_in(allocator());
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
    let mut left = BTreeSet::new_in(&domain);
    let mut right = BTreeSet::new_in(allocator());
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
