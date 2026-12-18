use std::{
    cell::Cell,
    collections::BTreeMap,
    hash::{BuildHasher, Hasher},
    mem::MaybeUninit,
    num::NonZeroUsize,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
};

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline};
use allocx_buffer::BufferSource;
use allocx_core::{AllocError, ReserveError};
use allocx_hash::{Backend, HashMap, InsertOutcome, Swiss};
use allocx_testkit::{
    FaultInjectingAllocator, GrantRecorder, InspectStatsExt, ModelAllocator, ModelConfig,
};

#[cfg(feature = "tpht-chained")]
use allocx_hash::TphtChained;

#[cfg(all(feature = "diagnostics", feature = "tpht-chained"))]
use allocx_hash::ChainedMap;

#[cfg(all(
    feature = "tpht-chained",
    feature = "diagnostics",
    not(miri),
    target_pointer_width = "64"
))]
use allocx_hash::{ChainedConfig, HashSet};

#[repr(align(8192))]
struct Region([MaybeUninit<u8>; 8192]);

struct Seed(u64);

struct Changing(Cell<u64>);

struct H(u64);

impl Hasher for H {
    fn write(&mut self, bytes: &[u8]) {
        for &x in bytes {
            self.0 = self.0.rotate_left(7) ^ u64::from(x);
        }
    }

    fn write_u64(&mut self, value: u64) {
        self.0 ^= value;
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

impl BuildHasher for Seed {
    type Hasher = H;

    fn build_hasher(&self) -> H {
        H(self.0)
    }
}

impl Clone for Seed {
    fn clone(&self) -> Self {
        Self(!self.0)
    }
}

impl BuildHasher for Changing {
    type Hasher = H;

    fn build_hasher(&self) -> H {
        let n = self.0.get();
        self.0.set(n.wrapping_add(1));
        H(n)
    }
}

fn model() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: if cfg!(miri) { 1 << 16 } else { 8 << 20 },
        max_alignment: 4096,
        max_metadata_records: 12,
    })
    .expect("region")
}

#[test]
fn swiss_before_and_after_a_tombstone_cleanup_refusal() {
    let a = model();
    for fail in [2, 3] {
        let gate = FaultInjectingAllocator::new(&a, NonZeroUsize::new(fail));
        let mut m = HashMap::<u64, u64, _, _>::with_hasher_in(Seed(0), &gate);
        m.try_reserve(56).expect("four groups");
        for i in 0..56 {
            m.try_insert(i * 4, i).expect("fill");
        }
        for i in 0..16 {
            assert_eq!(m.remove(&(i * 4)), Some(i));
        }
        assert_eq!(m.capacity(), 40);
        assert_eq!(m.get_many([&0, &64, &220]), [None, Some(&16), Some(&55)]);
        let [None, Some(x), Some(y)] = m.try_get_disjoint_mut([&0, &64, &220]).expect("tombstones")
        else {
            panic!("incorrect tombstone lookup")
        };
        assert_eq!((*x, *y), (16, 55));
        assert_eq!(
            m.try_insert(64, 700).expect("after tombstones"),
            InsertOutcome::Replaced {
                unused_key: 64,
                old_value: 16
            }
        );
        let addr = ptr::from_ref(m.get(&64).expect("original"));
        let error = m.try_insert(2, 3).expect_err("same-size rebuild");
        assert_eq!(error.error(), ReserveError::Alloc(AllocError::exhausted()));
        assert_eq!(error.into_inputs(), (2, 3));
        assert_eq!(m.capacity(), 40);
        assert_eq!(addr, ptr::from_ref(m.get(&64).expect("still present")));
        assert_eq!(a.inspect_stats().live_blocks(), Some(1));
        assert_eq!(m.try_insert(2, 3).expect("retry"), InsertOutcome::Inserted);
        assert_eq!(m.capacity(), 56);
        assert_eq!(m.get(&64), Some(&700));
        assert_eq!(m.get(&2), Some(&3));
        for i in 17..56 {
            assert_eq!(m.get(&(4 * i)), Some(&i));
        }
    }
    let mut small = HashMap::<u64, u64, _, _>::with_hasher_in(Seed(0), &a);
    small.try_insert(1, 1).expect("low lane");
    small.try_insert(2, 2).expect("high lane");
    assert_eq!(small.remove(&1), Some(1));
    assert_eq!(small.get(&2), Some(&2));
}

fn builder_contracts<B: Backend<u64>>() {
    let a = model();
    let mut m = HashMap::<u64, u64, _, _, B>::with_hasher_in(Seed(0), &a);
    let count = if cfg!(miri) { 20 } else { 400 };
    for i in 0..count {
        m.try_insert(i, i + 1).expect("fill");
    }
    let cloned = m.try_clone().expect("clone");
    assert_eq!(m, cloned);
    assert_ne!(m.hasher().0, cloned.hasher().0);
    let keys = [&1, &count, &3, &1];
    assert_eq!(m.get_many(keys), cloned.get_many(keys));
    let mut hostile = HashMap::<u64, u64, _, _, B>::with_hasher_in(Changing(Cell::new(0)), &a);
    for i in 0..count {
        hostile.try_insert(i % 7, i).expect("inconsistent hash");
        let _ = hostile.remove(&(i % 9));
        if i % 43 == 0 {
            hostile.try_reserve(17).expect("rehash");
        }
        assert_eq!(hostile.keys().count(), hostile.len());
    }
    hostile.retain(|_, _| false);
    assert_eq!(hostile.len(), 0);
}

#[test]
fn cloned_seed_is_used_and_unstable_hashes_do_not_break_ownership() {
    builder_contracts::<Swiss>();
    #[cfg(feature = "tpht-chained")]
    builder_contracts::<TphtChained>();
}

#[test]
fn clone_reprobes_after_tombstones_reseeding_and_downsizing() {
    let allocator = model();
    let mut source = HashMap::<u64, String, _, _>::with_hasher_in(Seed(0), &allocator);
    source.try_reserve(56).expect("reserve");
    // Fill one home group and spill into others, then leave a short table
    // and holes. Cloning flips the builder seed and halves the slot count.
    for i in 0..40 {
        source.try_insert(i * 4, i.to_string()).expect("insert");
    }
    for i in (0..40).step_by(2) {
        assert!(source.remove(&(i * 4)).is_some());
    }
    let mut copy = source.try_clone_in(&allocator).expect("clone");
    assert_eq!(copy.capacity(), 28);
    assert_eq!(copy.hasher().0, !source.hasher().0);
    assert_eq!(copy, source);
    for (k, v) in &source {
        assert_eq!(copy.remove(k).as_ref(), Some(v));
    }
    assert!(copy.is_empty());
    assert_eq!(source.len(), 20);
}

fn short_logs<B: Backend<u64>>() {
    let a = model();
    let mut map = HashMap::<u64, u64, _, _, B>::with_hasher_in(Seed(0), &a);
    map.try_reserve(3).expect("reserve");
    // Enumerate short edits against a single home, including replacements
    // and deleting from the middle of a chain after an earlier tail repair.
    let depth = if cfg!(miri) { 2 } else { 5 };
    for log in 0..6usize.pow(depth) {
        map.clear();
        let mut oracle = BTreeMap::new();
        for step in 0..depth {
            let edit = log / 6usize.pow(step) % 6;
            let key = (edit % 3 * 256) as u64;
            if edit < 3 {
                let value = u64::from(step);
                let old = oracle.insert(key, value);
                let outcome = map.try_insert(key, value).expect("put");
                assert_eq!(
                    outcome,
                    old.map_or(InsertOutcome::Inserted, |old_value| {
                        InsertOutcome::Replaced {
                            unused_key: key,
                            old_value,
                        }
                    })
                );
            } else {
                assert_eq!(map.remove(&key), oracle.remove(&key));
            }
            assert_eq!(map.len(), oracle.len());
            for k in [0, 256, 512] {
                assert_eq!(map.get(&k), oracle.get(&k));
            }
        }
    }
}

#[test]
fn enumerate_short_edit_sequences() {
    short_logs::<Swiss>();
    #[cfg(feature = "tpht-chained")]
    short_logs::<TphtChained>();
}

#[cfg(all(feature = "tpht-chained", feature = "diagnostics"))]
#[test]
fn reserved_pool_handles_forced_spills_and_sticky_flags() {
    let a = model();
    let gate = FaultInjectingAllocator::new(&a, NonZeroUsize::new(2));
    let mut m = ChainedMap::<u64, u64, _, _>::with_hasher_in(Seed(0), &gate);
    m.try_reserve(247).expect("two buckets");
    let suffix = [
        10u64, 15, 15, 17, 21, 22, 23, 23, 23, 31, 47, 48, 53, 53, 53, 53, 53,
    ];
    let keys: Vec<_> = (0..230u64)
        .map(|i| 2 * i)
        .chain(
            suffix
                .iter()
                .enumerate()
                .map(|(i, &q)| q + ((i as u64 + 230) << 6)),
        )
        .collect();
    for &k in &keys {
        assert_eq!(
            m.try_insert(k, k).expect("guaranteed"),
            InsertOutcome::Inserted
        );
    }
    assert_eq!(gate.requests_seen(), 1);
    let d = m.diagnostics();
    assert_eq!(d.spills, 5);
    assert_eq!(d.spill_placements, 5);
    assert_eq!(d.marked_heads, 1);
    assert_eq!(m.probe(&53).spill_scan, d.slots);
    let first = keys[242];
    let other = keys[246];
    assert_eq!(
        m.get_many([&first, &other, &53]),
        [Some(&first), Some(&other), None]
    );
    assert!(m.try_get_disjoint_mut([&other, &53, &other]).is_err());
    let [Some(x), None, Some(y)] = m
        .try_get_disjoint_mut([&first, &53, &other])
        .expect("separate spills")
    else {
        panic!("missing spill")
    };
    *x += 1;
    *y += *x;
    *y -= *x;
    *x -= 1;
    assert_eq!(
        m.try_insert(first, 888).expect("replacement"),
        InsertOutcome::Replaced {
            unused_key: first,
            old_value: first
        }
    );
    assert_eq!(m.remove(&first), Some(888));
    assert_eq!(m.diagnostics().spills, 4);
    for &k in &keys[243..] {
        assert_eq!(m.get(&k), Some(&k));
    }
    let removed = m.extract_if(|k, _| *k % 64 == 53).count();
    assert_eq!(removed, 4);
    assert_eq!(m.diagnostics().spills, 0);
    assert_eq!(m.diagnostics().marked_heads, 1);
    assert_eq!(m.diagnostics().spill_placements, 5);
    assert_eq!(m.probe(&53).spill_scan, 0);
    for &k in &keys[..242] {
        assert_eq!(m.get(&k), Some(&k));
    }
    m.clear();
    assert_eq!(m.diagnostics().marked_heads, 0);
    assert_eq!(gate.requests_seen(), 1);
}

#[cfg(all(
    feature = "tpht-chained",
    feature = "diagnostics",
    not(miri),
    target_pointer_width = "64"
))]
fn footprint<B: Backend<u64>>(bytes: usize, set_bytes: usize) {
    let a = model();
    let mut m = HashMap::<u64, u64, _, _, B>::with_hasher_in(Seed(0), &a);
    let mut s = HashSet::<u64, _, _, B>::with_hasher_in(Seed(0), &a);
    m.try_reserve(62259).expect("map");
    s.try_reserve(62259).expect("set");
    assert_eq!(m.diagnostics().bytes, bytes);
    assert_eq!(s.diagnostics().bytes, set_bytes);
    assert_eq!(a.inspect_stats().peak_live_bytes(), Some(bytes + set_bytes));
}

#[cfg(all(
    feature = "tpht-chained",
    feature = "diagnostics",
    not(miri),
    target_pointer_width = "64"
))]
#[test]
fn requested_bytes_match_geometry_and_growth_peak() {
    footprint::<Swiss>(2_228_224, 1_179_648);
    footprint::<TphtChained>(1_112_400, 601_352);
    footprint::<ChainedConfig<false, false>>(1_142_848, 617_576);
    let a = model();
    let mut m = HashMap::<u64, u64, _, _>::with_hasher_in(Seed(0), &a);
    m.try_reserve(57_344).expect("reserve");
    for i in 0..57_345 {
        m.try_insert(i, i).expect("insert");
    }
    assert_eq!(m.diagnostics().bytes, 2_228_224);
    assert_eq!(a.inspect_stats().peak_live_bytes(), Some(3_571_712));
}

fn reuse_engine<B: Backend<u32>>() {
    let mut bytes = Region([MaybeUninit::uninit(); 8192]);
    let a = Buddy::try_new_in(
        BufferSource::new(&mut bytes.0),
        Geometry::try_new(
            BuddyOptions {
                root_order: 13,
                min_order: 4,
            },
            1,
        )
        .expect("geometry"),
        Inline::<1, 128, 10>::new(),
    )
    .expect("buddy");
    let receipts = GrantRecorder::<_, 8>::new(&a);
    for _ in 0..3 {
        let mut m = HashMap::<u32, u64, _, _, B>::with_hasher_in(Seed(0), &receipts);
        for k in 0..125 {
            m.try_insert(k, k as u64 + 1).expect("growth");
            // A fixed table layout cannot turn Buddy rounding into extra buckets.
            let issued = receipts.last_goal().expect("table allocation");
            assert_eq!(issued, issued.request().exact());
        }
        assert_eq!(m.remove(&73), Some(74));
        assert_eq!(m.get(&124), Some(&125));
        drop(m);
        assert_eq!(a.inspect_stats().live_blocks(), Some(0));
        assert_eq!((receipts.live(), receipts.mismatches()), (0, 0));
    }
}

#[test]
fn reclaimed_blocks_are_reusable_by_the_next_table() {
    reuse_engine::<Swiss>();
    #[cfg(feature = "tpht-chained")]
    reuse_engine::<TphtChained>();
}

#[test]
fn borrowed_fold_keeps_physical_order_after_partial_consumption() {
    let a = model();
    let mut map = HashMap::<u64, u64, _, _>::with_hasher_in(Seed(0), &a);
    assert_eq!(map.iter().fold(9, |n, _| n + 1), 9);
    map.try_reserve(56).expect("four groups");
    for i in 0..56 {
        map.try_insert(i * 4, i).expect("fill");
    }
    // Repeated group starts create full, partly full and empty words.
    for i in [0, 7, 8, 15, 16, 18, 19, 37, 47, 55] {
        assert_eq!(map.remove(&(4 * i)), Some(i));
    }
    let mut expected = Vec::new();
    for (&k, &v) in &map {
        expected.push((k, v));
    }
    assert_eq!(expected.len(), map.len());
    for consumed in 0..=expected.len() {
        let mut pairs = map.iter();
        let mut keys = map.keys();
        let mut values = map.values();
        for &(k, v) in &expected[..consumed] {
            assert_eq!(pairs.next(), Some((&k, &v)));
            assert_eq!(keys.next(), Some(&k));
            assert_eq!(values.next(), Some(&v));
        }
        let tail = &expected[consumed..];
        assert_eq!(pairs.len(), tail.len());
        assert_eq!(
            pairs.fold(0, |i, (&k, &v)| {
                assert_eq!(tail[i], (k, v));
                i + 1
            }),
            tail.len()
        );
        assert_eq!(
            keys.fold(0, |i, &k| {
                assert_eq!(tail[i].0, k);
                i + 1
            }),
            tail.len()
        );
        assert_eq!(
            values.fold(0, |i, &v| {
                assert_eq!(tail[i].1, v);
                i + 1
            }),
            tail.len()
        );
    }
    let mut iter = map.iter_mut();
    let (_, first) = iter.next().expect("first");
    let (_, second) = iter.next().expect("second");
    *second = 22;
    *first = 11;
    assert_eq!(iter.by_ref().count(), expected.len() - 2);
    assert_eq!(iter.next(), None);
    assert_eq!(iter.next(), None);
    assert_eq!(map.get(&expected[0].0), Some(&11));
    assert_eq!(map.get(&expected[1].0), Some(&22));
}

#[test]
fn borrowed_fold_zst_values_and_unwind() {
    let a = model();
    let mut m = HashMap::<u64, (), _, _>::with_hasher_in(Seed(0), &a);
    for i in 0..35 {
        m.try_insert(i, ()).expect("insert");
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        m.iter().fold(0, |i, _| {
            assert_ne!(i, 17);
            i + 1
        })
    }));
    assert!(result.is_err());
    assert_eq!(m.values().fold(0, |n, &()| n + 1), 35);
    assert_eq!(m.keys().copied().sum::<u64>(), (0..35).sum::<u64>());
}

#[test]
fn iter_mut_retained_outputs_survive_advancing_unwinding_and_exhaustion() {
    fn exercise<B: Backend<u64>>() {
        let a = model();
        let mut m = HashMap::<u64, u64, _, _, B>::with_hasher_in(Seed(3), &a);
        assert!(m.iter_mut().next().is_none());
        m.try_reserve(100).expect("reserve sparse");
        for k in 0..45 {
            m.try_insert(17 * k, k).expect("insert");
        }
        for k in (0..45).step_by(3) {
            m.remove(&(17 * k)).expect("remove");
        }
        let keys: Vec<_> = m.keys().copied().collect();
        let mut it = m.iter_mut();
        let mut held = Vec::new();
        let (_, first) = it.next().expect("first");
        let result = catch_unwind(AssertUnwindSafe(|| {
            for _ in 0..11 {
                held.push(it.next().expect("next"));
            }
            panic!("stop with outstanding borrows");
        }));
        assert!(result.is_err());
        assert_eq!(it.size_hint(), (keys.len() - 12, Some(keys.len() - 12)));
        while let Some(pair) = it.next() {
            held.push(pair);
            assert_eq!(it.len() + held.len() + 1, keys.len());
        }
        assert_eq!(it.next(), None);
        assert_eq!(it.next(), None);
        for (i, (&k, v)) in held.into_iter().enumerate().rev() {
            assert_eq!(k, keys[i + 1]);
            *v = k + 1;
        }
        *first = keys[0] + 1;
        assert!(m.iter().all(|(&k, &v)| v == k + 1));
    }
    exercise::<Swiss>();
    #[cfg(feature = "tpht-chained")]
    exercise::<TphtChained>();
}

#[test]
fn iter_mut_zst_remains_exact_with_all_outputs_borrowed() {
    let a = model();
    let mut m = HashMap::<u64, (), _, _>::with_hasher_in(Seed(3), &a);
    for k in 0..30 {
        m.try_insert(k, ()).expect("insert");
    }
    let mut values = m.values_mut();
    let mut outputs = Vec::new();
    for n in (0..30).rev() {
        outputs.push(values.next().expect("live"));
        assert_eq!(values.len(), n);
    }
    assert!(values.next().is_none());
    for v in outputs.into_iter().rev() {
        *v = ();
    }
}
