use std::{
    borrow::Borrow,
    cell::Cell,
    cmp::Ordering,
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
};

use allocx_bplus::{BPlusTreeMap as Map, BPlusTreeSet as Set};
use allocx_testkit::{InspectStatsExt, ModelAllocator, ModelConfig, TraceEvent, TracingAllocator};

fn domain() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 262_144,
        max_alignment: 256,
        max_metadata_records: 192,
    })
    .expect("test domain")
}

#[test]
fn owning_edges_survive_clone_and_root_collapse() {
    let allocator = domain();
    let trace = TracingAllocator::new(&allocator, 12).expect("trace");
    let mut map = Map::new_in(&trace);
    for i in 0..65_u16 {
        map.try_insert(i, i + 1).expect("first split");
    }
    let mut copy = map.try_clone_in(&trace).expect("clone both child edges");
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(6));
    assert_eq!(map.pop_first(), Some((0, 1)));
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(4));
    drop(map);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(3));
    assert_eq!(copy.pop_last(), Some((64, 65)));
    assert_eq!(copy.pop_last(), Some((63, 64)));
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    drop(copy);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));

    let events = trace.try_snapshot().expect("node trace");
    assert!(!events.overflowed);
    assert_eq!(events.events.len(), 12);
    let mut live = Vec::new();
    for event in events.events {
        match event {
            TraceEvent::Allocate {
                request,
                granted,
                result: Ok(()),
                ..
            } => {
                assert_eq!(granted, Some(request.layout().size()));
                live.push(request);
            }
            TraceEvent::Release {
                request, granted, ..
            } => {
                assert_eq!(granted, Some(request.layout().size()));
                let slot = live
                    .iter()
                    .position(|r| *r == request)
                    .expect("matching node layout");
                live.swap_remove(slot);
            }
            _ => panic!("unexpected node event"),
        }
    }
    assert!(live.is_empty());
}

#[test]
fn shuffled_union_split_and_follow_up_edits_match_the_ordered_model() {
    let a = domain();
    let b = domain();
    let n = if cfg!(miri) { 24 } else { 300 };
    let mut actual = Map::new_in(&a);
    let mut expected = BTreeMap::new();
    let mut other = Map::new_in(&b);
    for i in 0..n {
        let k = (i * 37) % n;
        actual.try_insert(2 * k, k).expect("first tree");
        other.try_insert(3 * k, -k - 1).expect("second tree");
        expected.insert(2 * k, k);
    }
    expected.extend(other.iter().map(|(&k, &v)| (k, v)));
    actual.try_append(&mut other).expect("ordered union");
    assert_eq!(other.len(), 0);
    assert_eq!(b.inspect_stats().live_blocks(), Some(0));
    assert!(actual.iter().eq(expected.iter()));
    other.try_insert(-1, -1).expect("reuse empty source");
    actual.try_append(&mut other).expect("reused domain");
    expected.insert(-1, -1);
    for pivot in [-3, 0, 1, n / 3, n, 3 * n] {
        let mut right = actual.try_split_off(&pivot).expect("split");
        let mut expected_tail = expected.split_off(&pivot);
        assert!(actual.iter().eq(expected.iter()));
        assert!(right.iter().rev().eq(expected_tail.iter().rev()));
        assert_eq!(right.pop_first(), expected_tail.pop_first());
        assert_eq!(actual.pop_last(), expected.pop_last());
        actual.try_append(&mut right).expect("rejoin");
        expected.append(&mut expected_tail);
        assert!(actual.iter().eq(expected.iter()));
    }
    drop((actual, other));
    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
}

#[derive(Debug)]
struct Identity<'a> {
    key: &'a str,
    id: usize,
    compare: &'a Cell<bool>,
    drops: &'a Cell<usize>,
    panic: bool,
}

impl PartialEq for Identity<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl Eq for Identity<'_> {}

impl Ord for Identity<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        assert!(!self.compare.get(), "comparison");
        self.key.cmp(other.key)
    }
}

impl PartialOrd for Identity<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Borrow<str> for Identity<'_> {
    fn borrow(&self) -> &str {
        self.key
    }
}

impl Drop for Identity<'_> {
    fn drop(&mut self) {
        let bit = 1 << self.id;
        assert_eq!(self.drops.get() & bit, 0, "duplicate destruction");
        self.drops.set(self.drops.get() | bit);
        assert!(!self.panic, "displaced object");
    }
}

#[test]
fn precommit_comparison_and_postcommit_conflict_unwind_have_distinct_boundaries() {
    let a = domain();
    let b = domain();
    for panic_at in [0, 2, 1] {
        let compare = Cell::new(false);
        let drops = Cell::new(0);
        let item = |id| Identity {
            key: "equal",
            id,
            compare: &compare,
            drops: &drops,
            panic: panic_at != 0 && id == panic_at,
        };
        let mut left = Map::new_in(&a);
        let mut right = Map::new_in(&b);
        left.try_insert(item(0), item(1)).expect("left input");
        right.try_insert(item(2), item(3)).expect("right input");
        compare.set(true);
        assert!(catch_unwind(AssertUnwindSafe(|| left.try_append(&mut right))).is_err());
        compare.set(false);
        assert_eq!(drops.get(), 0);
        assert_eq!(left.get("equal").expect("left owner").id, 1);
        assert_eq!(right.get("equal").expect("right owner").id, 3);
        assert_eq!(a.inspect_stats().live_blocks(), Some(1));
        assert_eq!(b.inspect_stats().live_blocks(), Some(1));
        let result = catch_unwind(AssertUnwindSafe(|| left.try_append(&mut right)));
        assert_eq!(result.is_err(), panic_at != 0);
        let (key, value) = left.get_key_value("equal").expect("published");
        assert_eq!(key.id, 0);
        assert_eq!(value.id, 3);
        assert!(right.is_empty());
        assert_eq!(drops.get(), if panic_at == 2 { 4 } else { 6 });
        assert_eq!(a.inspect_stats().live_blocks(), Some(1));
        assert_eq!(b.inspect_stats().live_blocks(), Some(0));
        drop((left, right));
        assert_eq!(drops.get(), if panic_at == 2 { 13 } else { 15 });
        assert_eq!(a.inspect_stats().live_blocks(), Some(0));
    }
}

#[test]
fn set_keeps_left_key_and_supports_borrowed_unsized_pivots() {
    let a = domain();
    let b = domain();
    let compare = Cell::new(false);
    let drops = Cell::new(0);
    let item = |key, id| Identity {
        key,
        id,
        compare: &compare,
        drops: &drops,
        panic: false,
    };
    let mut pair = [Some(item("a", 0)), Some(item("d", 1))];
    let Ok(mut first) = Set::try_from_sorted_slots_in(&mut pair, &a) else {
        panic!("sorted keys")
    };
    let mut second = Set::new_in(&b);
    second.try_insert(item("a", 2)).expect("other");
    second.try_insert(item("f", 3)).expect("other");
    first.try_append(&mut second).expect("set union");
    assert_eq!(first.get("a").expect("left").id, 0);
    let Ok(right) = first.try_split_off_in("c", &b) else {
        panic!("absent pivot")
    };
    assert!(first.iter().map(|v| v.id).eq([0]));
    assert!(right.iter().map(|v| v.id).eq([1, 3]));
    drop(first);
    drop(second);
    drop(right);
    assert_eq!(drops.get(), 15);
    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
    assert_eq!(b.inspect_stats().live_blocks(), Some(0));
}

#[cfg(feature = "panic-api")]
#[test]
fn convenience_operations_use_supplied_domains() {
    let a = domain();
    let mut map = Map::new_in(&a);
    let mut set = Set::new_in(&a);
    for k in [1, 2, 3] {
        map.try_insert(k, ()).expect("map");
        set.try_insert(k).expect("set");
    }
    let mut map_tail = map.split_off(&2);
    let mut set_tail = set.split_off(&2);
    map.append(&mut map_tail);
    set.append(&mut set_tail);
    assert!(map.keys().eq(set.iter()));
    assert!(map_tail.is_empty() && set_tail.is_empty());
}
