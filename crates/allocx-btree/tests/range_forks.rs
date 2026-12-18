use std::{
    cell::Cell,
    cmp::Ordering,
    collections::BTreeMap as Oracle,
    ops::Bound::{Excluded, Included, Unbounded},
};

use allocx_btree::{BTreeMap as OrderedBTreeMap, BTreeSet as OrderedBTreeSet, Classic, RangeError};

use allocx_testkit::{FaultInjectingAllocator, ModelAllocator, ModelConfig};

type BTreeMap<K, V, A> = OrderedBTreeMap<K, V, A, Classic>;
type BTreeSet<K, A> = OrderedBTreeSet<K, A, Classic>;

type Domain = FaultInjectingAllocator<ModelAllocator>;

fn domain() -> Domain {
    let model = ModelAllocator::new(ModelConfig {
        region_bytes: 131_072,
        max_alignment: 64,
        max_metadata_records: 32,
    })
    .expect("model");
    FaultInjectingAllocator::new(model, None)
}

#[test]
fn equal_bounds_at_each_height_before_and_after_collapse() {
    let mut map = BTreeMap::with_backend_in(domain());
    for n in [0, 1, 15, 16, 160, 48, 7, 0] {
        while map.len() > n {
            map.pop_last().expect("shrink");
        }
        for k in map.len()..n {
            map.try_insert(k, ()).expect("grow");
        }
        for s in [0, 3, 7, 63, 127, 159, 160] {
            let closed = map.try_range(s..=s).expect("valid singleton");
            let len = usize::from(s < n);
            assert_eq!(closed.size_hint(), (len, Some(len)));
            assert_eq!(
                closed.clone().next_back().map(|p| *p.0),
                (s < n).then_some(s)
            );
            assert_eq!(closed.count(), len);
            for bounds in [(Excluded(s), Included(s)), (Included(s), Excluded(s))] {
                let mut view = map.try_range_mut(bounds).expect("empty");
                assert_eq!(view.size_hint(), (0, Some(0)));
                assert!(view.nth(usize::MAX).is_none());
                assert!(view.next_back().is_none());
            }
            assert!(matches!(
                map.try_range((Excluded(s), Excluded(s))),
                Err(RangeError::InvalidBounds)
            ));
        }
    }
    let mut zst = BTreeMap::with_backend_in(domain());
    assert_eq!(zst.try_range(..).expect("empty").count(), 0);
    zst.try_insert((), ()).expect("ZST key and value");
    assert_eq!(zst.try_range(..).expect("singleton").count(), 1);
    let mut view = zst.try_range_mut(()..=()).expect("equal bounds");
    let (_, value) = view.next_back().expect("present");
    assert!(view.next().is_none());
    *value = ();
}

#[test]
fn shared_count_matches_std_after_consuming_both_ends() {
    fn consume<I: DoubleEndedIterator>(iter: &mut I, step: usize) -> Option<I::Item> {
        match step % 4 {
            0 => iter.next(),
            1 => iter.next_back(),
            2 => iter.nth(step % 9),
            _ => iter.nth_back(step % 9),
        }
    }

    let mut map = BTreeMap::with_backend_in(domain());
    let mut set = BTreeSet::with_backend_in(domain());
    let mut oracle = Oracle::new();
    for i in 0..160_u16 {
        let key = [i; 32];
        map.try_insert(key, ()).expect("map");
        set.try_insert(key).expect("set");
        oracle.insert(key, ());
    }
    let requests = map.allocator().requests_seen();
    for bounds in [
        (Unbounded, Unbounded),
        (Unbounded, Excluded([63; 32])),
        (Included([127; 32]), Unbounded),
        (Included([7; 32]), Included([7; 32])),
        (Excluded([7; 32]), Excluded([8; 32])),
        (Included([6; 32]), Included([8; 32])),
        (Excluded([2; 32]), Included([141; 32])),
        (Included([160; 32]), Unbounded),
    ] {
        let mut pairs = map.try_range(bounds).expect("map bounds");
        let mut keys = set.try_range(bounds).expect("set bounds");
        let mut expected = oracle.range(bounds);
        for step in 0.. {
            let len = expected.clone().count();
            assert_eq!(pairs.clone().count(), len);
            assert_eq!(keys.clone().count(), len);
            if len == 0 {
                break;
            }
            let want = consume(&mut expected, step);
            assert_eq!(consume(&mut pairs, step), want);
            assert_eq!(consume(&mut keys, step), want.map(|p| p.0));
        }
    }
    assert_eq!(requests, map.allocator().requests_seen());
}

#[test]
fn mixed_skips_hold_issued_values_across_the_fork() {
    #[derive(Debug)]
    #[repr(align(64))]
    struct Aligned(usize);
    let mut map = BTreeMap::with_backend_in(domain());
    let mut oracle = Oracle::new();
    for k in 0..160 {
        map.try_insert(k, Aligned(k)).expect("insert");
        oracle.insert(k, k);
    }
    let requests = map.allocator().requests_seen();
    for (lo, hi) in [(0, 6), (3, 15), (1, 61), (2, 77), (62, 143), (110, 159)] {
        for mask in 0..=u8::MAX {
            if cfg!(miri) && !matches!(mask, 0 | 0x55 | 0xa5 | 0xff) {
                continue;
            }
            let mut bits = u32::from(mask);
            let mut range = map.try_range_mut(lo..=hi).expect("valid");
            let mut expected = oracle.range(lo..=hi);
            let mut held = Vec::new();
            loop {
                let n = expected.clone().count();
                let (lower, upper) = range.size_hint();
                assert!(lower <= n && upper.is_none_or(|limit| n <= limit));
                let skip = ((bits >> 1) & 7) as usize;
                let (got, want) = if mask & (1 << (held.len() % 8)) == 0 {
                    (range.nth(skip), expected.nth(skip))
                } else {
                    (range.nth_back(skip), expected.nth_back(skip))
                };
                assert_eq!(got.as_ref().map(|pair| *pair.0), want.map(|pair| *pair.0));
                let Some(pair) = got else { break };
                held.push(pair);
                bits = bits.wrapping_mul(1664525).wrapping_add(1013904223);
            }
            assert_eq!(range.size_hint(), (0, Some(0)));
            assert!(range.nth_back(usize::MAX).is_none());
            assert!(range.next().is_none());
            for (k, value) in held {
                assert_eq!(*k, value.0);
                value.0 = *k;
            }
        }
    }
    assert_eq!(requests, map.allocator().requests_seen());
}

#[derive(Debug)]
struct Changing<'a>(u32, &'a Cell<Option<u32>>);

impl PartialEq for Changing<'_> {
    fn eq(&self, rhs: &Self) -> bool {
        self.0 == rhs.0
    }
}

impl Eq for Changing<'_> {}

impl PartialOrd for Changing<'_> {
    fn partial_cmp(&self, rhs: &Self) -> Option<Ordering> {
        Some(self.cmp(rhs))
    }
}

impl Ord for Changing<'_> {
    fn cmp(&self, rhs: &Self) -> Ordering {
        let Some(seed) = self.1.get() else {
            return self.0.cmp(&rhs.0);
        };
        let seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        self.1.set(Some(seed));
        if self.0 == u32::MAX {
            return Ordering::Less;
        }
        (seed >> 30).cmp(&1)
    }
}

#[test]
fn changing_order_during_construction_never_crosses_or_recompares() {
    let state = Cell::new(None);
    let key = |n| Changing(n, &state);
    let mut map = BTreeMap::with_backend_in(domain());
    for k in 0..160 {
        map.try_insert(key(k), k).expect("insert");
    }
    for seed in 0..if cfg!(miri) { 12 } else { 2048 } {
        state.set(Some(seed));
        let mut view = map.try_range_mut(key(u32::MAX)..key(1)).expect("accepted");
        let after = state.get();
        let mut held = Vec::new();
        let mut seen = [false; 160];
        loop {
            assert!(held.len() <= seen.len());
            let next = if held.len() % 3 == 0 {
                view.next_back()
            } else {
                view.next()
            };
            let Some((k, value)) = next else { break };
            assert!(!seen[k.0 as usize]);
            seen[k.0 as usize] = true;
            held.push((k, value));
        }
        assert!(view.next_back().is_none());
        assert_eq!(view.size_hint(), (0, Some(0)));
        assert_eq!(after, state.get());
        for (k, v) in held {
            assert_eq!(k.0, *v);
            *v = k.0;
        }
    }
}
