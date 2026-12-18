use std::{
    cell::{Cell, RefCell},
    cmp::Ordering,
    ops::Bound::{Excluded, Included, Unbounded},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::eq,
};

use allocx_btree::{
    BTreeMap as OrderedBTreeMap, BTreeSet as OrderedBTreeSet, Classic, Entry, InsertOutcome,
    RangeError,
};

#[cfg(miri)]
use allocx_bench::HostSystem;

use allocx_testkit::FaultInjectingAllocator;

#[cfg(not(miri))]
use allocx_testkit::{ModelAllocator, ModelConfig};

type BTreeMap<K, V, A> = OrderedBTreeMap<K, V, A, Classic>;
type BTreeSet<K, A> = OrderedBTreeSet<K, A, Classic>;

#[cfg(not(miri))]
type Domain = FaultInjectingAllocator<ModelAllocator>;
#[cfg(miri)]
type Domain = FaultInjectingAllocator<HostSystem>;

fn domain() -> Domain {
    #[cfg(not(miri))]
    let allocator = ModelAllocator::new(ModelConfig {
        region_bytes: 65_536,
        max_alignment: 64,
        max_metadata_records: 128,
    })
    .expect("model domain");
    // The lookup tests compare call sequences and allocator request counts.
    // No model placement property is under test; keep the request counter.
    #[cfg(miri)]
    let allocator = HostSystem;
    FaultInjectingAllocator::new(allocator, None)
}

#[derive(Default, Debug)]
struct Trace {
    compared: RefCell<Vec<(i32, i32)>>,
    projected: RefCell<Vec<i32>>,
    fail_at: Cell<Option<usize>>,
    dropped: Cell<usize>,
}

#[derive(Debug)]
struct Key<'a>(i32, &'a Trace);

impl PartialEq for Key<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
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
        let mut seen = self.1.compared.borrow_mut();
        seen.push((self.0, other.0));
        assert_ne!(self.1.fail_at.get(), Some(seen.len()), "comparison panic");
        self.0.cmp(&other.0)
    }
}

impl Drop for Key<'_> {
    fn drop(&mut self) {
        self.1.dropped.set(self.1.dropped.get() + 1);
    }
}

fn oracle(len: i32, q: i32) -> (i32, Vec<(i32, i32)>) {
    let mut low = 0;
    let mut high = len;
    let mut seen = Vec::new();
    while low < high {
        let middle = low + (high - low) / 2;
        let key = 2 * middle + 1;
        seen.push((key, q));
        match key.cmp(&q) {
            Ordering::Less => low = middle + 1,
            Ordering::Equal => return (middle, seen),
            Ordering::Greater => high = middle,
        }
    }
    (low, seen)
}

#[test]
fn every_node_size_hit_gap_and_comparison_panic() {
    let trace = Trace::default();
    let mut map = BTreeMap::with_backend_in(domain());
    let mut cases = 0;
    for len in 0_i32..=15 {
        if len != 0 {
            map.try_insert(Key(2 * len - 1, &trace), len - 1)
                .expect("append");
        }
        let requests = map.allocator().requests_seen();
        for rank in 0..=2 * len {
            let q = Key(rank, &trace);
            let (slot, expected) = oracle(len, rank);
            let hit = rank % 2 != 0;
            let answer = hit.then_some(slot);
            trace.compared.borrow_mut().clear();
            assert_eq!(map.get(&q).copied(), answer);
            assert_eq!(*trace.compared.borrow(), expected);
            assert!(expected.len() <= ((len + 1) as u32).next_power_of_two().ilog2() as usize);
            trace.compared.borrow_mut().clear();
            assert_eq!(map.get_mut(&q).map(|v| *v), answer);
            assert_eq!(*trace.compared.borrow(), expected);
            assert_eq!(map.contains_key(&q), hit);
            assert_eq!(
                map.get_key_value(&q).map(|(k, v)| (k.0, *v)),
                answer.map(|v| (rank, v))
            );
            #[cfg(feature = "diagnostics")]
            {
                let mut steps = 0;
                trace.compared.borrow_mut().clear();
                map.diagnostic_search(&q, |step| {
                    assert!(step.leaf);
                    assert_eq!(step.depth, 0);
                    assert_eq!(step.entries, len as usize);
                    assert_eq!(step.slot, slot as usize);
                    assert_eq!(step.found, hit);
                    steps += 1;
                });
                assert_eq!(steps, usize::from(len != 0));
                assert_eq!(*trace.compared.borrow(), expected);
            }
            if !cfg!(miri) || matches!(len, 7 | 15) && matches!(rank, 0 | 1 | 14 | 29 | 30) {
                for fail in 1..=expected.len() {
                    trace.compared.borrow_mut().clear();
                    trace.fail_at.set(Some(fail));
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        if let Some(v) = map.get_mut(&q) {
                            *v = -1;
                        }
                    }));
                    trace.fail_at.set(None);
                    assert!(result.is_err());
                    assert_eq!(*trace.compared.borrow(), &expected[..fail]);
                    assert!(map.values().copied().eq(0..len));
                }
            }
            trace.compared.borrow_mut().clear();
            let entry = map.try_entry(q).expect("preflight");
            assert_eq!(matches!(entry, Entry::Occupied(_)), hit);
            assert_eq!(*trace.compared.borrow(), expected);
            cases += 1;
        }
        assert_eq!(map.allocator().requests_seen(), requests);
        assert_eq!(trace.dropped.get(), cases);
    }
    assert_eq!(cases, 256);
    drop(map);
    assert_eq!(trace.dropped.get(), cases + 15);
}

#[test]
fn word_sized_keys_follow_the_editor_midpoints_for_borrowed_queries() {
    use std::borrow::Borrow;

    #[repr(transparent)]
    #[derive(Debug, Eq, PartialEq, Ord, PartialOrd)]
    struct Indirect<'a>(&'a Key<'a>);

    impl<'a> Borrow<Key<'a>> for Indirect<'a> {
        fn borrow(&self) -> &Key<'a> {
            self.0.1.projected.borrow_mut().push(self.0.0);
            self.0
        }
    }

    let trace = Trace::default();
    // Keys are stored in reverse address order: the probe must still use Ord.
    let keys: Vec<_> = (0..=320).rev().map(|n| Key(n, &trace)).collect();
    let key = |n| &keys[320 - n];
    let mut map = BTreeMap::with_backend_in(domain());
    for len in [6, 7, 8, 16, 160] {
        for i in map.len()..len {
            map.try_insert(Indirect(key(2 * i + 1)), i).expect("insert");
        }
        let requests = map.allocator().requests_seen();
        for rank in 0..=2 * len {
            let q = key(rank);
            trace.compared.borrow_mut().clear();
            let hit = matches!(
                map.try_entry(Indirect(q)).expect("entry"),
                Entry::Occupied(_)
            );
            let expected = trace.compared.take();
            assert_eq!(hit, rank % 2 == 1);
            assert_eq!(map.get_mut(q).copied(), hit.then_some(rank / 2));
            assert_eq!(trace.compared.take(), expected);
            assert!(
                trace
                    .projected
                    .take()
                    .into_iter()
                    .eq(expected.iter().map(|pair| pair.0))
            );
        }
        assert_eq!(map.allocator().requests_seen(), requests);
    }
}

#[test]
fn wide_probes_borrow_once_per_midpoint_and_stop_on_equality() {
    use std::borrow::Borrow;

    #[repr(align(32))]
    #[derive(Debug, Eq, PartialEq, Ord, PartialOrd)]
    struct Wide<'a>(Key<'a>);

    impl<'a> Borrow<Key<'a>> for Wide<'a> {
        fn borrow(&self) -> &Key<'a> {
            let key = &self.0;
            key.1.projected.borrow_mut().push(key.0);
            key
        }
    }

    let trace = Trace::default();
    let wide = |k| Wide(Key(k, &trace));
    let mut map = BTreeMap::with_backend_in(domain());
    for len in [6, 7, 8, 15, 16, 160] {
        for i in map.len() as i32..len {
            map.try_insert(wide(2 * i + 1), i).expect("insert");
        }
        let requests = map.allocator().requests_seen();
        for rank in 0..=2 * len {
            // The editor still uses ordinary midpoint search. Check the full
            // trajectory, including the handoff between both node shapes.
            trace.compared.borrow_mut().clear();
            let hit = matches!(
                map.try_entry(wide(rank)).expect("preflight"),
                Entry::Occupied(_)
            );
            assert_eq!(hit, rank % 2 == 1);
            let expected = trace.compared.take();
            let query = Key(rank, &trace);
            assert_eq!(
                map.get(&query).copied(),
                (rank % 2 == 1).then_some(rank / 2)
            );
            assert_eq!(trace.compared.take(), expected);
            assert!(
                trace
                    .projected
                    .take()
                    .into_iter()
                    .eq(expected.iter().map(|pair| pair.0))
            );
            // A panic at any of the fixed-stride probes must not cause
            // a speculative projection or expose a mutable value.
            if len == 7 {
                for fail in 1..=expected.len() {
                    trace.fail_at.set(Some(fail));
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        if let Some(value) = map.get_mut(&query) {
                            *value = -1;
                        }
                    }));
                    trace.fail_at.set(None);
                    assert!(result.is_err());
                    assert_eq!(trace.compared.take(), &expected[..fail]);
                    assert!(
                        trace
                            .projected
                            .take()
                            .into_iter()
                            .eq(expected[..fail].iter().map(|pair| pair.0))
                    );
                    assert!(map.values().copied().eq(0..len));
                }
            }
        }
        assert_eq!(map.allocator().requests_seen(), requests);
    }
}

#[test]
fn wide_probes_use_the_entire_borrowed_slice_across_splits() {
    let mut map = BTreeMap::with_backend_in(domain());
    let mut set = BTreeSet::with_backend_in(domain());
    let key = |i| [42_u64, 42, 42, i];
    for i in 0..160 {
        map.try_insert(key(2 * i), i).expect("map insert");
        set.try_insert(key(2 * i)).expect("set insert");
    }
    for i in 0..=320 {
        let q = key(i);
        let hit = i < 320 && i % 2 == 0;
        assert_eq!(map.get_mut(&q[..]).copied(), hit.then_some(i / 2));
        assert_eq!(map.contains_key(&q[..]), hit);
        assert_eq!(set.get(&q[..]), hit.then_some(&q));
        assert_eq!(map.get_key_value(&q[..]).map(|p| p.0), hit.then_some(&q));
    }
    assert!(!set.contains(&key(0)[..3]));
    assert!(!map.contains_key(&[42_u64, 42, 42, 0, 0][..]));
}

#[test]
fn terminal_gap_is_empty_but_leaf_gap_keeps_ancestor() {
    let trace = Trace::default();
    let key = |k| Key(k, &trace);
    let mut map = BTreeMap::with_backend_in(domain());
    for k in 0..160 {
        map.try_insert(key(k), k).expect("insert");
    }
    let requests = map.allocator().requests_seen();
    for (start, end) in [
        (Included(key(5)), Excluded(key(5))),
        (Excluded(key(63)), Included(key(63))),
    ] {
        trace.compared.borrow_mut().clear();
        let mut range = map.try_range_mut((start, end)).expect("equal half-open");
        assert_eq!(range.size_hint(), (0, Some(0)));
        assert!(range.nth_back(usize::MAX).is_none());
        assert!(range.next().is_none());
    }
    trace.compared.borrow_mut().clear();
    let outside = map.try_range(key(160)..key(999)).expect("past maximum");
    assert_eq!(outside.size_hint(), (0, Some(0)));
    assert_eq!(outside.count(), 0);
    let comparisons = trace.compared.take();
    assert_eq!(comparisons[0], (160, 999));
    assert!(
        comparisons[1..]
            .iter()
            .all(|&(_, rhs)| rhs == 160 || rhs == 999)
    );
    for split in [7, 63, 127, 151] {
        // At the last slot of the left subtree, a real parent key can
        // still be owed, even when immediate parents have no next edge.
        trace.compared.borrow_mut().clear();
        let mut view = map
            .try_range_mut((Excluded(key(split - 1)), Included(key(split + 1))))
            .expect("around separator");
        trace.fail_at.set(Some(trace.compared.borrow().len() + 1));
        let (k, v) = view.next().expect("internal");
        assert_eq!(k.0, split);
        let (other, w) = view.next_back().expect("next leaf");
        assert_eq!(other.0, split + 1);
        assert!(view.next_back().is_none());
        assert!(view.nth(usize::MAX).is_none());
        *v += 1;
        *w += 2;
        trace.fail_at.set(None);
        assert_eq!(map.get(&key(split)), Some(&(split + 1)));
        assert_eq!(map.get(&key(split + 1)), Some(&(split + 3)));
        assert_eq!(
            map.try_range(key(split)..=key(split))
                .expect("singleton")
                .count(),
            1
        );
    }
    assert_eq!(map.allocator().requests_seen(), requests);
}

#[test]
fn projecting_borrowed_set_bounds_checks_errors_before_empty_shortcuts() {
    let mut set = BTreeSet::with_backend_in(domain());
    for count in [0, 32] {
        for i in 0..count {
            set.try_insert(format!("k{i:02}")).expect("insert");
        }
        for bounds in [
            (Excluded("k99"), Excluded("k99")),
            (Included("k99"), Included("k90")),
        ] {
            assert!(matches!(
                set.try_range::<str, _>(bounds),
                Err(RangeError::InvalidBounds)
            ));
        }
        let mut left = set
            .try_range::<str, _>((Unbounded, Excluded("k00")))
            .expect("left");
        assert_eq!(left.next_back(), None);
        let mut right = set
            .try_range::<str, _>((Excluded("k31"), Unbounded))
            .expect("right");
        assert_eq!(right.size_hint(), (0, Some(0)));
        assert_eq!(right.nth(usize::MAX), None);
        assert_eq!(right.next_back(), None);
    }
    assert!(set.contains("k07"));
    assert_eq!(
        set.try_range::<str, _>((Included("k07"), Included("k07")))
            .expect("separator")
            .next()
            .map(String::as_str),
        Some("k07")
    );
}

#[cfg(feature = "diagnostics")]
#[test]
fn diagnostics_report_physical_edges_and_stop_at_the_first_hit() {
    let trace = Trace::default();
    let key = |i| Key(i, &trace);
    let mut map = BTreeMap::with_backend_in(domain());
    for i in 0..160 {
        map.try_insert(key(2 * i), i).expect("insert");
    }
    let shape = map.diagnostic_structure();
    let mut internal = 0;
    let mut leaf = 0;
    let requests = map.allocator().requests_seen();
    for i in -1..=319 {
        let q = key(i);
        trace.compared.borrow_mut().clear();
        let result = map.get_key_value(&q);
        let comparisons = trace.compared.take();
        let mut path = Vec::new();
        map.diagnostic_search(&q, |step| path.push(step));
        assert_eq!(*trace.compared.borrow(), comparisons);
        let last = path.pop().expect("nonempty tree");
        assert_eq!(last.depth, path.len());
        assert_eq!(last.found, result.is_some());
        assert_eq!(last.leaf, last.depth == shape.height);
        assert!(last.slot <= last.entries);
        if last.found {
            assert!(last.slot < last.entries);
            let (stored, value) = result.expect("key");
            assert_eq!((stored.0, *value), (i, i / 2));
            assert!(!eq(stored, &q));
            leaf += usize::from(last.leaf);
            internal += usize::from(!last.leaf);
        } else {
            assert!(last.leaf);
        }
        trace.compared.borrow_mut().clear();
        let entry = map.try_entry(q).expect("multi-level preflight");
        assert_eq!(matches!(entry, Entry::Occupied(_)), last.found);
        assert_eq!(*trace.compared.borrow(), comparisons);
        for (depth, step) in path.iter().enumerate() {
            assert_eq!(step.depth, depth);
            assert!(!step.leaf && !step.found);
            assert!(step.slot <= step.entries);
            if i == -1 {
                assert_eq!(step.slot, 0);
            } else if i == 319 {
                assert_eq!(step.slot, step.entries);
            }
        }
    }
    assert_eq!(
        internal,
        shape
            .internal_payload
            .as_ref()
            .expect("classic payload")
            .entries
    );
    assert_eq!(leaf, shape.leaf_entries);
    assert_eq!(map.allocator().requests_seen(), requests);
}

#[test]
fn bounds_are_checked_before_yielding_mutable_slots() {
    let trace = Trace::default();
    let key = |i| Key(i, &trace);
    let mut map = BTreeMap::with_backend_in(domain());
    for k in 0..32 {
        map.try_insert(key(k * 2), k).expect("insert");
    }
    let requests = map.allocator().requests_seen();
    let cases = [(4, 11), (9, 10), (10, 12), (10, 13), (10, 16)];
    for (a, b) in cases {
        trace.compared.borrow_mut().clear();
        let bounds = || (Included(key(a)), Excluded(key(b)));
        let mut range = map.try_range_mut(bounds()).expect("valid");
        let before = trace.compared.take();
        trace.fail_at.set(Some(1));
        let mut expected = (0..32).filter(|k| (a..b).contains(&(k * 2)));
        let left = range.next();
        let right = range.next_back();
        let rest = range.map(|(_, v)| *v).collect::<Vec<_>>();
        assert_eq!(left.map(|(_, v)| *v), expected.next());
        assert_eq!(right.map(|(_, v)| *v), expected.next_back());
        assert!(rest.into_iter().eq(expected));
        trace.fail_at.set(None);
        for fail in 1..=before.len() {
            trace.compared.borrow_mut().clear();
            trace.fail_at.set(Some(fail));
            let result = catch_unwind(AssertUnwindSafe(|| {
                for (_, value) in map.try_range_mut(bounds()).expect("valid") {
                    *value = -1;
                }
            }));
            trace.fail_at.set(None);
            assert!(result.is_err());
            assert_eq!(*trace.compared.borrow(), &before[..fail]);
            assert!(map.values().copied().eq(0..32));
        }
    }
    assert_eq!(map.allocator().requests_seen(), requests);
}

#[test]
fn insert_probes_only_the_unbroken_left_spine_before_any_edit() {
    let stored = Trace::default();
    let incoming = Trace::default();
    #[cfg(not(miri))]
    let model = ModelAllocator::new(ModelConfig {
        region_bytes: 262_144,
        max_alignment: 64,
        max_metadata_records: 256,
    })
    .expect("model");
    #[cfg(miri)]
    let model = HostSystem;
    let mut map = BTreeMap::with_backend_in(FaultInjectingAllocator::new(model, None));
    // Four levels with a single separator (511) in the root. Distinguish
    // staying on edge zero from taking it again after leaving the spine.
    for i in 0..1100 {
        map.try_insert(Key(i, &stored), i).expect("fill");
    }
    let requests = map.allocator().requests_seen();
    for (q, expected) in [
        (63, &[511, 63][..]),
        (7, &[511, 63, 7]),
        (0, &[511, 63, 7, 0]),
        (64, &[511, 63, 319, 191, 127, 95, 79, 71, 67, 65, 64]),
        (
            512,
            &[511, 831, 703, 639, 575, 543, 527, 519, 515, 513, 512],
        ),
        (-1, &[511, 63, 7, 0]),
    ] {
        let key = || Key(q, &incoming);
        stored.compared.borrow_mut().clear();
        let _ = map.get(&key());
        let midpoints = stored.compared.take();
        let _ = map.try_entry(key()).expect("entry");
        assert_eq!(stored.compared.take(), midpoints);
        let sequence: Vec<_> = expected.iter().map(|&k| (k, q)).collect();
        for fail in 1..=sequence.len() {
            // Keep the first, the internal handoff and the final comparison.
            if cfg!(miri) && fail > 3 && fail != sequence.len() {
                continue;
            }
            stored.fail_at.set(Some(fail));
            let result = catch_unwind(AssertUnwindSafe(|| map.try_insert(key(), -1)));
            stored.fail_at.set(None);
            assert!(result.is_err());
            assert_eq!(stored.compared.take(), &sequence[..fail]);
            assert!(
                map.iter()
                    .map(|(k, v)| (k.0, *v))
                    .eq((0..1100).map(|i| (i, i)))
            );
        }
        let result = map.try_insert(key(), q).expect("insert");
        assert_eq!(stored.compared.take(), sequence);
        if q < 0 {
            assert!(matches!(result, InsertOutcome::Inserted));
            assert_eq!(map.first_key_value().map(|(k, _)| k.0), Some(q));
        } else {
            let InsertOutcome::Replaced {
                unused_key,
                old_value,
            } = result
            else {
                panic!("equal key must replace");
            };
            assert!(eq(unused_key.1, &incoming));
            assert_eq!(old_value, q);
            assert!(eq(map.get_key_value(&key()).expect("stored").0.1, &stored));
        }
        assert_eq!(map.allocator().requests_seen(), requests);
    }
}

#[test]
fn insert_departure_search_excludes_the_probed_key_in_a_full_leaf() {
    let trace = Trace::default();
    let mut map = BTreeMap::with_backend_in(domain());
    let key = |i| Key(i, &trace);
    // Root [14], left leaf [-1..=13]. One root comparison, one first
    // key probe and at most four midpoint probes in the 14-key suffix.
    for i in (0..32).step_by(2).chain((-1..14).step_by(2)) {
        map.try_insert(key(i), i).expect("fill");
    }
    let requests = map.allocator().requests_seen();
    for i in -1..=13 {
        trace.compared.borrow_mut().clear();
        assert!(matches!(
            map.try_insert(key(i), i).expect("replace"),
            InsertOutcome::Replaced { .. }
        ));
        let sequence = trace.compared.take();
        assert_eq!(&sequence[..2], &[(14, i), (-1, i)]);
        assert!(sequence.len() <= 6);
        assert!(sequence[2..].iter().all(|(k, _)| *k > -1));
        if i == 0 {
            assert_eq!(sequence.len(), 6);
        }
    }
    assert_eq!(map.allocator().requests_seen(), requests);
}
