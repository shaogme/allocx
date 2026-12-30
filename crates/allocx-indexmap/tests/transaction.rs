#[path = "transaction/support.rs"]
mod support;

use allocx_bench::HostSystem;
use allocx_core::{AllocError, TryFromIterIn};
use allocx_indexmap::{
    GrantPolicy, Growth, IndexMap, IndexSet, InsertOutcome, ReserveError, ReservePolicy,
};
use core::{
    cell::Cell,
    hash::{BuildHasherDefault, Hash, Hasher},
    iter::from_fn,
    mem::forget,
    ptr::from_ref,
};
use std::{
    hash::DefaultHasher,
    panic::{AssertUnwindSafe, catch_unwind},
};
use support::{Failure, Gate};

type Build = BuildHasherDefault<DefaultHasher>;

#[derive(Default)]
struct ConstantHasher;

impl Hasher for ConstantHasher {
    fn finish(&self) -> u64 {
        1
    }

    fn write(&mut self, _: &[u8]) {}
}

#[test]
fn either_stage_refuses_without_publishing_or_losing_a_receipt() {
    let gate = Gate::new();
    let mut m =
        IndexMap::try_with_capacity_and_hasher_in(14, Build::default(), &gate).expect("initial");
    for i in 0..14_u64 {
        m.try_insert(i, i + 50).expect("reserved");
    }
    let base = from_ref(m.get_at(0).expect("value").1);
    let stats = m.storage_stats();
    let cap = m.insertion_capacity();
    assert_eq!(cap, 14);
    for offset in [1, 2] {
        let generations = gate.generations();
        gate.fail_on(offset, Failure::Error);
        let error = m.try_insert(14, 24).expect_err("refused");
        assert_eq!(error.error(), AllocError::exhausted().into());
        assert_eq!(error.into_value(), (14, 24));
        assert_eq!(m.storage_stats(), stats);
        assert_eq!(m.insertion_capacity(), cap);
        assert_eq!(from_ref(m.get_at(0).expect("same").1), base);
        assert!(
            m.iter()
                .map(|(&k, &v)| (k, v))
                .eq((0..14).map(|i| (i, i + 50)))
        );
        assert_eq!((gate.live(), gate.mismatches()), (2, 0));
        assert_eq!(gate.generations() - generations, offset - 1);
    }
    m.try_reserve(11).expect("retry");
    gate.seal(true);
    let calls = gate.calls();
    for i in 14..25 {
        assert_eq!(
            m.try_insert(i, i).expect("guaranteed"),
            InsertOutcome::Inserted { rank: i as usize }
        );
    }
    assert_eq!(gate.calls(), calls);
    drop(m);
    assert_eq!((gate.live(), gate.mismatches()), (0, 0));
}

#[test]
fn a_precommit_unwind_retires_the_prepared_directory() {
    let gate = Gate::new();
    let mut m =
        IndexMap::try_with_capacity_and_hasher_in(14, Build::default(), &gate).expect("initial");
    m.try_insert(4_u32, 11_u32).expect("one");
    let stats = m.storage_stats();
    let calls = gate.calls();
    gate.fail_on(2, Failure::Unwind);
    assert!(catch_unwind(AssertUnwindSafe(|| m.try_reserve(14))).is_err());
    assert_eq!(gate.calls() - calls, 2);
    assert_eq!(m.storage_stats(), stats);
    assert_eq!(m.get(&4), Some(&11));
    assert_eq!(gate.live(), 2);
    drop(m);
    assert_eq!((gate.live(), gate.mismatches()), (0, 0));
}

#[test]
fn directory_only_tombstone_cleanup_and_entries_only_resize() {
    let gate = Gate::new();
    let h = BuildHasherDefault::<ConstantHasher>::default();
    let mut m = IndexMap::with_hasher_in(h, &gate);
    for i in 0..4 {
        m.try_insert(i, i).expect("first four");
    }
    let dir = m.storage_stats().directory_slots;
    let before = gate.calls();
    m.try_reserve_with(4, ReservePolicy::exact())
        .expect("entries only");
    assert_eq!(gate.calls() - before, 1);
    assert_eq!(
        (m.insertion_capacity(), m.storage_stats().directory_slots),
        (8, dir)
    );
    m.try_reserve(24).expect("both");
    for i in 4..26 {
        m.try_insert(i, i).expect("fill groups");
    }
    for i in 0..4 {
        assert_eq!(m.shift_remove_key(&i), Some((i, i)));
    }
    let base = from_ref(m.get_at(0).expect("first").1);
    let slots = m.storage_stats().directory_slots;
    assert_eq!(m.storage_stats().tombstones, 4);
    let before = gate.calls();
    m.try_reserve(6).expect("same-shape cleanup");
    assert_eq!(gate.calls() - before, 0);
    assert_eq!(m.storage_stats().tombstones, 0);
    assert_eq!(m.storage_stats().directory_slots, slots);
    assert_eq!(from_ref(m.get_at(0).expect("same").1), base);
    assert_eq!(m.insertion_capacity(), 28);
    drop(m);
    assert_eq!((gate.live(), gate.mismatches()), (0, 0));
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Action {
    Neither,
    Hash,
    Compare,
}

#[derive(Debug)]
struct Key<'a> {
    id: u32,
    action: &'a Cell<Action>,
}

impl Hash for Key<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        assert_ne!(self.action.get(), Action::Hash);
        0.hash(state);
    }
}

impl PartialEq for Key<'_> {
    fn eq(&self, other: &Self) -> bool {
        assert_ne!(self.action.get(), Action::Compare);
        self.id == other.id
    }
}

impl Eq for Key<'_> {}

#[test]
fn callbacks_are_not_used_during_directory_rebuild_or_rank_repair() {
    let action = Cell::new(Action::Neither);
    let make = |id| Key {
        id,
        action: &action,
    };
    let mut m = IndexMap::with_hasher_in(Build::default(), HostSystem);
    m.try_insert(make(7), 2).expect("7");
    m.try_insert(make(3), 4).expect("3");
    let before = m.storage_stats();
    for failure in [Action::Hash, Action::Compare] {
        action.set(failure);
        assert!(catch_unwind(AssertUnwindSafe(|| m.try_insert(make(9), 6))).is_err());
        assert_eq!(m.storage_stats(), before);
        assert_eq!(m.keys().map(|k| k.id).collect::<Vec<_>>(), [7, 3]);
    }
    action.set(Action::Hash);
    m.try_reserve(40).expect("only cached hashes");
    m.swap_ranks(0, 1).expect("integer repair");
    assert_eq!(m.shift_remove_at(0).map(|(k, v)| (k.id, v)), Some((3, 4)));
    assert_eq!(m.pop_last().map(|(k, v)| (k.id, v)), Some((7, 2)));
}

#[derive(Debug)]
struct DropValue<'a> {
    id: usize,
    counts: &'a Cell<[usize; 6]>,
    unwind: bool,
}

impl Drop for DropValue<'_> {
    fn drop(&mut self) {
        let mut counts = self.counts.get();
        counts[self.id] += 1;
        self.counts.set(counts);
        assert!(!self.unwind, "injected destructor panic");
    }
}

#[test]
fn clear_detaches_before_panic_and_owned_iter_drops_the_unique_tail() {
    let gate = Gate::new();
    let counts = Cell::new([0; 6]);
    let mut m = IndexMap::with_hasher_in(Build::default(), &gate);
    for (id, unwind) in [(0, false), (1, true), (2, false)] {
        m.try_insert(
            id,
            DropValue {
                id,
                counts: &counts,
                unwind,
            },
        )
        .expect("clear fixtures");
    }
    assert!(catch_unwind(AssertUnwindSafe(|| m.clear())).is_err());
    assert!(m.is_empty());
    assert!(m.get(&0).is_none() && m.get(&1).is_none() && m.get(&2).is_none());
    assert_eq!(counts.get(), [1, 1, 0, 0, 0, 0]);
    for id in 3..6 {
        m.try_insert(
            id,
            DropValue {
                id,
                counts: &counts,
                unwind: false,
            },
        )
        .expect("reuse");
    }
    let mut iter = m.into_iter();
    assert_eq!(gate.live(), 1);
    drop(iter.next().expect("first"));
    drop(iter.next_back().expect("last"));
    assert_eq!(iter.len(), 1);
    drop(iter);
    assert_eq!(counts.get(), [1, 1, 0, 1, 1, 1]);
    assert_eq!((gate.live(), gate.mismatches()), (0, 0));
}

#[test]
fn build_failure_gives_prefix_exact_failed_item_and_unread_tail() {
    let gate = Gate::new();
    gate.fail_on(3, Failure::Error);
    let input = [
        (3, 5),
        (2, 11),
        (3, 7),
        (1, 9),
        (15, 21),
        (17, 22),
        (20, 23),
    ];
    let result = IndexMap::<u64, u64, _, Build>::try_from_iter_in(input, &gate);
    let mut parts = match result {
        Ok(_) => panic!("the first growth must be rejected"),
        Err(err) => err.into_parts(),
    };
    assert!(
        parts
            .partial
            .iter()
            .map(|(&k, &v)| (k, v))
            .eq([(3, 7), (2, 11), (1, 9), (15, 21)])
    );
    assert_eq!(parts.failed, (17, 22));
    parts
        .partial
        .try_insert(parts.failed.0, parts.failed.1)
        .expect("retry failed only");
    assert_eq!(parts.remaining.next(), Some((20, 23)));
    assert_eq!(parts.remaining.next(), None);

    let mut set = IndexSet::with_hasher_in(Build::default(), HostSystem);
    let mut source = [Some(1), None, Some(2)].into_iter();
    let mut stream = from_fn(|| source.next().flatten());
    set.try_extend(&mut stream).expect("first None stops");
    assert_eq!(set.iter().copied().collect::<Vec<_>>(), [1]);
    assert_eq!(stream.next(), Some(2));
}

#[test]
fn maintenance_at_unchanged_geometry_works_with_a_sealed_endpoint() {
    let gate = Gate::new();
    let cases = [
        [49_usize, 64, 48, 8],
        [112, 128, 111, 1],
        [896, 1024, 895, 1],
    ];
    for [filled, slots, tombstones, dirty_limit] in cases {
        if cfg!(miri) && slots > 128 {
            continue;
        }
        let mut m = IndexMap::try_with_capacity_and_hasher_in(
            filled,
            BuildHasherDefault::<ConstantHasher>::default(),
            &gate,
        )
        .expect("preallocate both sides");
        for i in 0..filled {
            m.try_insert(i, i + 10).expect("existing capacity");
        }
        let survivor = if slots == 64 { filled - 1 } else { 0 };
        for i in (0..filled).rev().filter(|&k| k != survivor) {
            assert_eq!(m.swap_remove_key(&i), Some((i, i + 10)));
        }
        let stats = m.storage_stats();
        assert_eq!(
            (stats.directory_slots, stats.tombstones),
            (slots, tombstones)
        );
        assert_eq!(m.insertion_capacity(), dirty_limit);
        let ptr = from_ref(m.get(&survivor).expect("survivor"));
        let before = (gate.calls(), gate.generations());
        gate.seal(true);
        m.try_reserve(dirty_limit)
            .expect("reclaim tombstones in original directory");
        assert_eq!(m.storage_stats().tombstones, 0);
        assert_eq!(m.storage_stats().directory_slots, slots);
        assert_eq!(from_ref(m.get(&survivor).expect("survivor")), ptr);
        assert_eq!((gate.calls(), gate.generations()), before);
        gate.seal(false);
        drop(m);
        assert_eq!((gate.live(), gate.mismatches()), (0, 0));
    }
}

#[test]
fn dirty_directory_stays_unchanged_if_required_entry_renewal_fails_or_unwinds() {
    let gate = Gate::new();
    let mut map = IndexMap::try_with_capacity_and_hasher_in(
        17,
        BuildHasherDefault::<ConstantHasher>::default(),
        &gate,
    )
    .expect("reserved fixture storage");
    for i in 0_u32..17 {
        map.try_insert(i, i + 1).expect("reserved fixture storage");
    }
    for i in (0..16).rev() {
        assert_eq!(map.swap_remove_key(&i), Some((i, i + 1)));
    }
    let before = map.storage_stats();
    let ptr = from_ref(map.get(&16).expect("remaining key"));
    let generation = gate.generations();
    let capacity = map.insertion_capacity();
    assert_eq!(
        [
            before.directory_slots,
            before.tombstones,
            before.entry_slots
        ],
        [32, 16, 17]
    );
    assert_eq!(capacity, 12);
    for failure in [Failure::Error, Failure::Unwind] {
        let calls = gate.calls();
        gate.fail_on(1, failure);
        let result = catch_unwind(AssertUnwindSafe(|| map.try_reserve(18)));
        match failure {
            Failure::Error => assert_eq!(
                result.expect("ordinary refusal"),
                Err(AllocError::exhausted().into())
            ),
            Failure::Unwind => assert!(result.is_err()),
        }
        assert_eq!(map.storage_stats(), before);
        assert_eq!(map.insertion_capacity(), capacity);
        assert_eq!(map.get_at(0), Some((&16, &17)));
        assert_eq!(from_ref(map.get(&16).expect("remaining key")), ptr);
        assert_eq!(
            [gate.calls(), gate.generations(), gate.live()],
            [calls + 1, generation, 2]
        );
    }
    let calls = gate.calls();
    map.try_reserve(18).expect("reserved fixture storage");
    assert_eq!(
        (gate.calls(), map.storage_stats().tombstones),
        (calls + 1, 0)
    );
    assert_eq!(map.insertion_capacity(), 28);
    drop(map);
    assert_eq!((gate.live(), gate.mismatches()), (0, 0));
}

#[test]
fn shrink_prepares_new_directory_before_entries_and_leaves_both_old_tickets_on_failure() {
    let gate = Gate::new();
    let mut map = IndexMap::try_with_capacity_and_hasher_in(100, Build::default(), &gate)
        .expect("reserved fixture storage");
    for i in 0_u32..3 {
        map.try_insert(i, 2 * i).expect("reserved fixture storage");
    }
    let before = map.storage_stats();
    assert_eq!(before.directory_slots, 128);
    let ptr = from_ref(map.get(&0).expect("first key"));
    let unchanged = gate.calls();
    map.try_shrink_to(usize::MAX)
        .expect("reserved fixture storage");
    assert_eq!(gate.calls(), unchanged);
    for offset in [1, 2] {
        for failure in [Failure::Error, Failure::Unwind] {
            let calls = gate.calls();
            let generation = gate.generations();
            gate.fail_on(offset, failure);
            let result = catch_unwind(AssertUnwindSafe(|| map.try_shrink_to(8)));
            match failure {
                Failure::Error => assert_eq!(
                    result.expect("ordinary refusal"),
                    Err(AllocError::exhausted().into())
                ),
                Failure::Unwind => assert!(result.is_err()),
            }
            assert_eq!(
                [gate.calls(), gate.generations(), gate.live()],
                [calls + offset, generation + offset - 1, 2]
            );
            assert_eq!(map.storage_stats(), before);
            for i in 0_u32..3 {
                assert_eq!(map.rank_of(&i), Some(i as usize));
                assert_eq!(map.get_at(i as usize), Some((&i, &(2 * i))));
            }
            assert_eq!(from_ref(map.get(&0).expect("first key")), ptr);
        }
    }
    map.try_shrink_to(8).expect("reserved fixture storage");
    let s = map.storage_stats();
    assert_eq!(
        [s.entry_slots, s.directory_slots, map.insertion_capacity()],
        [8, 16, 8]
    );
    assert_eq!(s.entry_granted_bytes, s.entry_requested_bytes);
    map.clear();
    assert_eq!(gate.live(), 2);
    gate.seal(true);
    map.try_shrink_to_fit().expect("reserved fixture storage");
    assert_eq!(
        [gate.live(), map.insertion_capacity(), gate.mismatches()],
        [0, 0, 0]
    );
}

#[test]
fn retain_panic_restores_unvisited_order_before_rejected_destructors() {
    let gate = Gate::new();
    let counts = Cell::new([0; 6]);
    let mut map = IndexMap::with_hasher_in(Build::default(), &gate);
    for id in 0..6 {
        map.try_insert(
            id,
            DropValue {
                id,
                counts: &counts,
                unwind: false,
            },
        )
        .expect("reserved fixture storage");
    }
    let ptr = from_ref(map.get_at(0).expect("first rank").1);
    let calls = gate.calls();
    gate.seal(true);
    let mut visited = Vec::new();
    let result = catch_unwind(AssertUnwindSafe(|| {
        map.retain(|&key, value| {
            visited.push(key);
            if key == 4 {
                value.id = 4;
                panic!("predicate at four");
            }
            key % 2 == 0
        })
    }));
    assert!(result.is_err());
    assert_eq!(visited, [0, 1, 2, 3, 4]);
    let order = [0, 2, 4, 5];
    assert!(map.keys().copied().eq(order));
    for (rank, key) in order.into_iter().enumerate() {
        assert_eq!(map.rank_of(&key), Some(rank));
    }
    assert_eq!(from_ref(map.get(&0).expect("first key")), ptr);
    assert_eq!(counts.get(), [0, 1, 0, 1, 0, 0]);
    assert_eq!(gate.calls(), calls);
    drop(map);
    assert_eq!(counts.get(), [1; 6]);
    assert_eq!((gate.live(), gate.mismatches()), (0, 0));
}

#[test]
fn panicking_rejected_drop_or_forgotten_drain_cannot_leave_a_live_rank() {
    let gate = Gate::new();
    let counts = Cell::new([0; 6]);
    let mut map = IndexMap::with_hasher_in(Build::default(), &gate);
    for id in 0..4 {
        map.try_insert(
            id,
            DropValue {
                id,
                counts: &counts,
                unwind: id == 1,
            },
        )
        .expect("reserved fixture storage");
    }
    assert!(catch_unwind(AssertUnwindSafe(|| map.retain(|&key, _| key != 1))).is_err());
    assert_eq!(counts.get(), [0, 1, 0, 0, 0, 0]);
    assert!(map.keys().copied().eq([0, 2, 3]));
    assert_eq!(map.get(&2).expect("second survivor").id, 2);
    let mut drain = map.drain_range(1..3).expect("reserved fixture storage");
    assert_eq!(drain.len(), 2);
    let (key, value) = drain.next_back().expect("removed tail");
    assert_eq!(key, 3);
    drop(value);
    forget(drain);
    assert!(map.keys().copied().eq([0]));
    assert!(map.get(&2).is_none());
    map.try_insert(
        4,
        DropValue {
            id: 4,
            counts: &counts,
            unwind: false,
        },
    )
    .expect("reserved fixture storage");
    drop(map);
    // Only forgotten value 2 is abandoned; its payload has no allocated resource.
    assert_eq!(counts.get(), [1, 1, 0, 1, 1, 0]);
    assert_eq!((gate.live(), gate.mismatches()), (0, 0));
}

#[test]
fn growing_entries_uses_clean_geometry_but_does_not_overpromise_insertions() {
    let gate = Gate::new();
    let mut map = IndexMap::try_with_capacity_and_hasher_in(
        17,
        BuildHasherDefault::<ConstantHasher>::default(),
        &gate,
    )
    .expect("allocate 17 entries");
    for i in 0_u32..17 {
        map.try_insert(i, i + 1).expect("reserved");
    }
    for i in 0..4 {
        assert!(map.swap_remove_key(&i).is_some());
    }
    let before = map.storage_stats();
    assert_eq!(
        [
            before.entry_slots,
            before.directory_slots,
            before.tombstones
        ],
        [17, 32, 4]
    );
    let width = before.entry_requested_bytes / 17;
    let bound = ReservePolicy::new(
        Growth::Doubling,
        GrantPolicy::Bounded {
            max_bytes: 24 * width,
        },
    );
    let calls = gate.calls();
    assert_eq!(
        map.try_reserve_with(6, bound),
        Err(ReserveError::GrantCeilingTooSmall {
            requested_bytes: 28 * width,
            max_bytes: 24 * width,
        })
    );
    assert_eq!(gate.calls(), calls);
    assert_eq!(map.storage_stats(), before);
    map.try_reserve_with(6, ReservePolicy::exact())
        .expect("explicit minimum fits");
    assert_eq!(map.storage_stats().entry_requested_bytes, 19 * width);
    map.try_reserve(8).expect("doubling clipped at clean C");
    assert_eq!(map.storage_stats().entry_requested_bytes, 28 * width);
    assert_eq!(map.insertion_capacity(), 24);
    assert_eq!(map.compact_tombstones(), 4);
    assert_eq!(map.insertion_capacity(), 28);
    drop(map);
    assert_eq!((gate.live(), gate.mismatches()), (0, 0));
}

#[test]
fn clustered_short_suffix_repair_never_decrements_a_rank_twice() {
    let builder = BuildHasherDefault::<ConstantHasher>::default();
    let mut map = IndexMap::try_with_capacity_and_hasher_in(106, builder, HostSystem)
        .expect("room for seven colliding groups");
    let mut expected: Vec<u32> = (0..106).collect();
    for &key in &expected {
        map.try_insert(key, key + 1).expect("reserved");
    }
    // The late ranks all have the same tag. Finding one of them can succeed
    // within a few groups even when looking up the entire short suffix cannot.
    for tail in [9, 1, 10, 0, 11, 3] {
        let rank = expected.len() - tail - 1;
        let removed = expected.remove(rank);
        assert_eq!(map.shift_remove_at(rank), Some((removed, removed + 1)));
        assert_eq!(map.rank_of(&removed), None);
        assert!(map.iter().map(|(&k, _)| k).eq(expected.iter().copied()));
        for (rank, &key) in expected.iter().enumerate() {
            assert_eq!(map.rank_of(&key), Some(rank));
        }
    }
}

#[test]
fn clean_keep_and_replace_preserve_both_owners_on_first_stage_refusal_or_unwind() {
    for capacity in [4_u32, 14] {
        let gate = Gate::new();
        let mut map =
            IndexMap::try_with_capacity_and_hasher_in(capacity as usize, Build::default(), &gate)
                .expect("exact initial capacity");
        for key in 0..capacity {
            map.try_insert(key, key + 1).expect("reserved");
        }
        let stats = map.storage_stats();
        let generation = gate.generations();
        let first = from_ref(map.get(&0).expect("first"));
        assert_eq!(map.insertion_capacity(), capacity as usize);
        for failure in [Failure::Error, Failure::Unwind] {
            let calls = gate.calls();
            gate.fail_on(1, failure);
            let attempted = catch_unwind(AssertUnwindSafe(|| map.try_insert(capacity, 100)));
            match failure {
                Failure::Error => {
                    let e = attempted.expect("did not unwind").expect_err("rejected");
                    assert_eq!(e.error(), AllocError::exhausted().into());
                    assert_eq!(e.into_value(), (capacity, 100));
                }
                Failure::Unwind => assert!(attempted.is_err()),
            }
            assert_eq!([gate.calls(), gate.generations()], [calls + 1, generation]);
            assert_eq!(map.storage_stats(), stats);
            assert_eq!(from_ref(map.get(&0).expect("same first")), first);
            assert!(
                map.iter()
                    .map(|(&k, &v)| (k, v))
                    .eq((0..capacity).map(|k| (k, k + 1)))
            );
            assert_eq!(map.get(&capacity), None);
        }
        assert_eq!(
            map.try_insert(capacity, 100).expect("retry"),
            InsertOutcome::Inserted {
                rank: capacity as usize
            }
        );
        drop(map);
        assert_eq!([gate.live(), gate.mismatches()], [0, 0]);
    }
}
