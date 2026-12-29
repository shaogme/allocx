#[path = "transaction/support.rs"]
mod support;

use allocx_bench::HostSystem;
use allocx_core::{AllocError, TryFromIterIn};
use allocx_indexmap::{IndexMap, IndexSet, InsertOutcome, ReservePolicy};
use core::{
    cell::Cell,
    hash::{BuildHasherDefault, Hash, Hasher},
    iter::from_fn,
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
    assert_eq!(gate.calls() - before, 1);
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
