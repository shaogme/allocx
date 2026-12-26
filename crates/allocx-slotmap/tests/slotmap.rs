use core::{
    cell::Cell,
    hash::Hash,
    num::NonZeroUsize,
    ptr::{eq, from_ref},
};
use std::{
    collections::{BTreeMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
    thread_local,
};

use allocx_core::{AllocError, AllocatorAware, NewIn, TryReserve, TryWithCapacityIn};
use allocx_slotmap::{
    GrantPolicy, Growth, MissingKey, ReserveError, ReservePolicy, SlotKey, SlotMap, SlotPairMut,
};
use allocx_testkit::{
    FaultInjectingAllocator, GrantFault, GrantRecorder, ModelAllocator, ModelConfig,
};

#[derive(Debug)]
struct Tracked<'a> {
    value: u64,
    drops: &'a Cell<u32>,
}

impl Drop for Tracked<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

#[derive(Debug)]
struct DropBomb<'a> {
    seen: &'a Cell<u32>,
    panic_next: &'a Cell<bool>,
}

impl Drop for DropBomb<'_> {
    fn drop(&mut self) {
        self.seen.set(self.seen.get() + 1);
        assert!(!self.panic_next.replace(false), "test destructor");
    }
}

#[derive(Debug)]
#[repr(align(64))]
struct Aligned<'a>(Tracked<'a>);

#[derive(Debug)]
#[repr(align(64))]
struct Zst;

struct LedgerEntry {
    key: SlotKey,
    checksum: u64,
}

fn model() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 65_536,
        max_alignment: 64,
        max_metadata_records: 8,
    })
    .expect("model region")
}

fn panic_before_handoff() {
    panic!("test precommit allocator panic");
}

#[test]
fn only_explicit_reservation_or_first_insert_issues_an_empty_table_block() {
    let endpoint = GrantRecorder::<_, 1>::new(model());
    let mut table = SlotMap::<u64, _>::new_in(&endpoint);
    assert!(table.is_empty());
    table.clear();
    table.try_reserve(0).expect("valid fixture operation");
    assert_eq!(table.iter().count(), 0);
    assert_eq!(table.usable_slot_capacity(), 0);
    assert_eq!(table.insertion_headroom(), 0);
    assert_eq!(table.requested_bytes(), 0);
    assert_eq!(table.granted_bytes(), 0);
    assert_eq!(endpoint.generation(), 0);
    assert_eq!(
        table.try_reserve(usize::MAX),
        Err(ReserveError::CapacityOverflow)
    );
    assert_eq!(endpoint.generation(), 0);
    let key = table.try_insert(3).expect("valid fixture operation");
    assert_eq!(table.get(key), Some(&3));
    assert_eq!(endpoint.generation(), 1);
    assert_eq!(endpoint.live(), 1);
    drop(table);
    assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
}

#[test]
fn slot_spans_exclude_reservations_but_keep_history_and_reused_positions() {
    let endpoint = model();
    let mut table = SlotMap::try_with_capacity_in(8, &endpoint).expect("valid fixture operation");
    assert_eq!(table.issued_slot_span(), 0);
    assert!(table.usable_slot_capacity() >= 8);
    let first = table.try_insert(1).expect("valid fixture operation");
    let second = table.try_insert(2).expect("valid fixture operation");
    assert_eq!((first.slot_index(), second.slot_index()), (0, 1));
    assert_eq!(table.issued_slot_span(), 2);
    table.try_reserve(10).expect("valid fixture operation");
    assert_eq!(table.issued_slot_span(), 2);
    assert_eq!(table.remove(second), Some(2));
    let reused = table.try_insert(3).expect("valid fixture operation");
    assert_eq!(reused.slot_index(), second.slot_index());
    assert_ne!(reused, second);
    assert_eq!(table.get(second), None);
    assert_eq!(table.get(reused), Some(&3));
    table.clear();
    assert_eq!(table.issued_slot_span(), 2);
    assert!(table.is_empty());
}

#[test]
fn typed_keys_do_not_claim_instance_identity_or_own_tag() {
    fn check_key_type<K: Copy + Send + Sync + Eq + Hash>() {}
    check_key_type::<SlotKey<Rc<()>>>();
    let endpoint = model();
    let mut left = SlotMap::<u32, _, SlotKey<Rc<()>>>::with_key_in(&endpoint);
    let mut right =
        <SlotMap<u32, _, SlotKey<Rc<()>>> as TryWithCapacityIn>::try_with_capacity_in(1, &endpoint)
            .expect("valid fixture operation");
    let a = left.try_insert(7).expect("valid fixture operation");
    let b = right.try_insert(8).expect("valid fixture operation");
    assert_eq!(a, b);
    assert_eq!(left.get(b), Some(&7));
    assert_eq!(right.get(a), Some(&8));
    let farther = left.try_insert(9).expect("valid fixture operation");
    assert!(right.get(farther).is_none());

    let mut through_trait = <SlotMap<u32, _, SlotKey<Rc<()>>> as NewIn>::new_in(&endpoint);
    TryReserve::try_reserve(&mut through_trait, 4).expect("valid fixture operation");
    assert!(through_trait.insertion_headroom() >= 4);
    assert!(eq(*AllocatorAware::allocator(&through_trait), &endpoint));
}

#[test]
fn zigzag_iter_mut_visits_each_live_entry_once_with_distinct_borrows() {
    let endpoint = model();
    let mut table = SlotMap::new_in(&endpoint);
    let keys: Vec<_> = (0..40)
        .map(|n| table.try_insert(n).expect("valid fixture operation"))
        .collect();
    (1..39).step_by(3).for_each(|i| {
        assert_eq!(table.remove(keys[i]), Some(i));
        assert!(table.get_mut(keys[i]).is_none());
    });
    let mut visited = HashSet::new();
    let expected = table.len();
    {
        let mut iter = table.iter_mut();
        while let Some((a, va)) = iter.next() {
            let last = iter.next_back();
            *va += 100;
            assert!(visited.insert(a));
            if let Some((b, vb)) = last {
                *vb += 100;
                assert!(visited.insert(b));
            }
        }
        assert!(iter.next_back().is_none());
        assert!(iter.next().is_none());
    }
    assert_eq!(visited.len(), expected);
    for (i, key) in keys.into_iter().enumerate() {
        if visited.contains(&key) {
            assert_eq!(table.get(key), Some(&(100 + i)));
        } else {
            assert!(table.get(key).is_none());
        }
    }
}

#[test]
fn a_failed_first_issuance_returns_the_unmodified_value() {
    let endpoint = FaultInjectingAllocator::new(model(), NonZeroUsize::new(1));
    let drops = Cell::new(0);
    let mut table = SlotMap::new_in(&endpoint);
    let error = table
        .try_insert(Tracked {
            value: 17,
            drops: &drops,
        })
        .expect_err("expected refusal");
    assert_eq!(error.error(), AllocError::exhausted().into());
    assert_eq!(endpoint.requests_seen(), 1);
    assert!(table.is_empty());
    assert_eq!(table.insertion_headroom(), 0);
    assert_eq!(table.requested_bytes(), 0);
    let input = error.into_value();
    assert_eq!(input.value, 17);
    assert_eq!(drops.get(), 0);
    let key = table.try_insert(input).expect("valid fixture operation");
    assert_eq!(table.get(key).expect("valid fixture operation").value, 17);
    drop(table);
    assert_eq!(drops.get(), 1);
}

#[test]
fn a_refused_reserve_preserves_the_free_chain_and_the_original_live_block() {
    let endpoint = GrantRecorder::<_, 1>::new(model());
    let mut table = SlotMap::try_with_capacity_in(4, &endpoint).expect("valid fixture operation");
    let keys: Vec<_> = (0..4)
        .map(|i| table.try_insert(i).expect("valid fixture operation"))
        .collect();
    assert_eq!(table.remove(keys[1]), Some(1));
    assert_eq!(table.remove(keys[2]), Some(2));
    let prior_request = table.requested_bytes();
    let prior_goals = endpoint.generation();
    endpoint.inject(GrantFault::Refuse(AllocError::exhausted()));
    assert_eq!(table.try_reserve(3), Err(AllocError::exhausted().into()));
    assert_eq!(table.requested_bytes(), prior_request);
    assert_eq!(table.insertion_headroom(), 2);
    assert_eq!(table.len(), 2);
    assert_eq!(endpoint.generation(), prior_goals);
    assert_eq!(endpoint.live(), 1);
    assert_eq!(table.get(keys[0]), Some(&0));
    assert_eq!(table.get(keys[3]), Some(&3));
    for n in [9, 8] {
        let key = table.try_insert(n).expect("valid fixture operation");
        assert_eq!(table.get(key), Some(&n));
    }
    assert_eq!(endpoint.generation(), prior_goals);
    for key in [keys[1], keys[2]] {
        assert_eq!(table.remove(key), None);
    }
    drop(table);
    assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
}

#[test]
fn a_precommit_unwind_does_not_publish_a_slot_or_keep_the_new_value() {
    let drops = Cell::new(0);
    let endpoint = GrantRecorder::<_, 1>::new(model());
    let mut table = SlotMap::try_with_capacity_in(1, &endpoint).expect("valid fixture operation");
    let original = table
        .try_insert(Tracked {
            value: 1,
            drops: &drops,
        })
        .expect("valid fixture operation");
    let before = (table.requested_bytes(), table.granted_bytes());
    endpoint.inject(GrantFault::Callback(panic_before_handoff));
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _ = table.try_insert(Tracked {
            value: 2,
            drops: &drops,
        });
    }));
    assert!(result.is_err());
    assert_eq!(drops.get(), 1);
    assert_eq!(table.len(), 1);
    assert_eq!(
        table.get(original).expect("valid fixture operation").value,
        1
    );
    assert_eq!((table.requested_bytes(), table.granted_bytes()), before);
    assert_eq!(endpoint.live(), 1);
    drop(table);
    assert_eq!(drops.get(), 2);
    assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
}

#[test]
fn clear_commits_before_drop_unwinds_and_resumes_with_valid_keys() {
    let endpoint = GrantRecorder::<_, 1>::new(model());
    let seen = Cell::new(0);
    let panic_next = Cell::new(true);
    let mut table = SlotMap::try_with_capacity_in(4, &endpoint).expect("valid fixture operation");
    let keys: Vec<_> = (0..4)
        .map(|_| {
            table
                .try_insert(DropBomb {
                    seen: &seen,
                    panic_next: &panic_next,
                })
                .expect("valid fixture operation")
        })
        .collect();
    let previous = table.granted_bytes();
    assert!(catch_unwind(AssertUnwindSafe(|| table.clear())).is_err());
    assert_eq!(seen.get(), 1);
    assert_eq!(table.len(), 3);
    assert_eq!(table.granted_bytes(), previous);
    let previously_live: Vec<_> = keys
        .iter()
        .copied()
        .filter(|key| table.contains_key(*key))
        .collect();
    assert_eq!(previously_live.len(), 3);
    assert_eq!(table.insertion_headroom(), 1);
    let next = table
        .try_insert(DropBomb {
            seen: &seen,
            panic_next: &panic_next,
        })
        .expect("valid fixture operation");
    assert!(!keys.contains(&next));
    table.clear();
    assert_eq!(seen.get(), 5);
    assert!(keys.iter().all(|key| !table.contains_key(*key)));
    assert!(!table.contains_key(next));
    assert_eq!(table.insertion_headroom(), 4);
    drop(table);
    assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
}

#[test]
fn table_drop_unwind_still_retires_the_buffer_without_repeating_destructors() {
    let endpoint = GrantRecorder::<_, 1>::new(model());
    let seen = Cell::new(0);
    let panic_next = Cell::new(true);
    let mut table = SlotMap::try_with_capacity_in(2, &endpoint).expect("valid fixture operation");
    for _ in 0..2 {
        table
            .try_insert(DropBomb {
                seen: &seen,
                panic_next: &panic_next,
            })
            .expect("valid fixture operation");
    }
    assert!(catch_unwind(AssertUnwindSafe(|| drop(table))).is_err());
    assert!((1..=2).contains(&seen.get()));
    assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
}

#[test]
fn growth_moves_high_alignment_values_once_and_zst_still_need_slot_bytes() {
    let endpoint = GrantRecorder::<_, 2>::new(model());
    let drops = Cell::new(0);
    {
        let mut table = SlotMap::new_in(&endpoint);
        let keys: Vec<_> = (0..18)
            .map(|value| {
                table
                    .try_insert(Aligned(Tracked {
                        value,
                        drops: &drops,
                    }))
                    .expect("valid fixture operation")
            })
            .collect();
        assert!(endpoint.resizes() >= 2);
        for (value, key) in keys.into_iter().enumerate() {
            let stored = table.get(key).expect("valid fixture operation");
            assert!(from_ref(stored).is_aligned());
            assert_eq!(stored.0.value, value as u64);
        }
        assert_eq!(drops.get(), 0);
    }
    assert_eq!(drops.get(), 18);
    {
        let mut zst = SlotMap::new_in(&endpoint);
        let a = zst.try_insert(Zst).expect("valid fixture operation");
        let b = zst.try_insert(Zst).expect("valid fixture operation");
        assert_ne!(a, b);
        assert!(zst.requested_bytes() > 0);
        assert!(zst.remove(a).is_some());
        assert!(zst.contains_key(b));
        assert!(!zst.contains_key(a));
    }
    assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
}

#[test]
fn drop_of_zero_sized_values_is_counted_per_logical_entry() {
    thread_local!(static DROPS: Cell<u32> = const { Cell::new(0) });

    #[derive(Debug)]
    struct CountedZst;

    impl Drop for CountedZst {
        fn drop(&mut self) {
            DROPS.set(DROPS.get() + 1);
        }
    }

    DROPS.set(0);
    let endpoint = model();
    let mut table = SlotMap::new_in(&endpoint);
    let removed = table
        .try_insert(CountedZst)
        .expect("valid fixture operation");
    for _ in 0..11 {
        table
            .try_insert(CountedZst)
            .expect("valid fixture operation");
    }
    let value = table.remove(removed).expect("valid fixture operation");
    assert_eq!(DROPS.get(), 0);
    drop(value);
    assert_eq!(DROPS.get(), 1);
    table.clear();
    assert_eq!(DROPS.get(), 12);
    drop(table);
    assert_eq!(DROPS.get(), 12);
}

#[test]
fn bounded_growth_checks_the_selected_minimum_before_issuing() {
    let endpoint = GrantRecorder::<_, 1>::new(model());
    let mut table = SlotMap::try_with_capacity_in(2, &endpoint).expect("valid fixture operation");
    let exact = table.requested_bytes();
    let k = table.try_insert(4_u64).expect("valid fixture operation");
    let policy = ReservePolicy::new(Growth::Doubling, GrantPolicy::Bounded { max_bytes: 1 });
    assert_eq!(table.try_reserve_with(1, policy), Ok(()));
    let last = table
        .try_insert_with_policy(6, policy)
        .expect("valid fixture operation");
    assert_eq!(table.get(last), Some(&6));
    let refused = table
        .try_insert_with_policy(8, policy)
        .expect_err("expected refusal");
    assert_eq!(
        refused.error(),
        ReserveError::GrantCeilingTooSmall {
            requested_bytes: 2 * exact,
            max_bytes: 1,
        }
    );
    assert_eq!(refused.into_value(), 8);
    assert_eq!(endpoint.generation(), 1);
    assert_eq!(endpoint.resizes(), 0);
    assert_eq!(table.get(k), Some(&4));
}

fn audit_model(
    table: &SlotMap<(usize, u64), &ModelAllocator>,
    live: &BTreeMap<usize, LedgerEntry>,
    retired: &[SlotKey],
) {
    assert_eq!(table.len(), live.len());
    let observed: BTreeMap<_, _> = table
        .iter()
        .map(|(key, &(id, checksum))| {
            assert_eq!(key, live[&id].key);
            (id, checksum)
        })
        .collect();
    assert_eq!(observed.len(), live.len());
    for (id, entry) in live {
        assert_eq!(observed[id], entry.checksum);
        assert_eq!(table.get(entry.key), Some(&(*id, entry.checksum)));
    }
    for &key in retired {
        assert!(table.get(key).is_none());
    }
}

#[test]
fn random_trace_matches_an_independent_monotone_id_ledger() {
    let endpoint = model();
    let mut table = SlotMap::new_in(&endpoint);
    let mut live = BTreeMap::<usize, LedgerEntry>::new();
    let mut issued = HashSet::new();
    let mut retired = Vec::new();
    let mut seed = 0x2f5a_9b84_1d77_c038_u64;
    let count = if cfg!(miri) { 320 } else { 1800 };
    for id in 0..count {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        match seed % 31 {
            0 => {
                table.clear();
                retired.extend(live.values().map(|e| e.key));
                live.clear();
            }
            1..=8 if !live.is_empty() => {
                let chosen = (seed >> 8) as usize % live.len();
                let &member = live.keys().nth(chosen).expect("valid fixture operation");
                let e = live.remove(&member).expect("valid fixture operation");
                assert_eq!(table.remove(e.key), Some((member, e.checksum)));
                assert_eq!(table.remove(e.key), None);
                retired.push(e.key);
            }
            9..=14 if !live.is_empty() => {
                let chosen = (seed >> 8) as usize % live.len();
                let (_, e) = live
                    .iter_mut()
                    .nth(chosen)
                    .expect("valid fixture operation");
                e.checksum ^= seed;
                table.get_mut(e.key).expect("valid fixture operation").1 ^= seed;
            }
            15 => {
                let count = (seed >> 6) as usize % 37;
                table.try_reserve(count).expect("valid fixture operation");
                assert!(table.insertion_headroom() >= count);
            }
            _ => {
                let key = table
                    .try_insert((id, seed))
                    .expect("valid fixture operation");
                assert!(issued.insert(key), "same table issued a key twice");
                live.insert(
                    id,
                    LedgerEntry {
                        key,
                        checksum: seed,
                    },
                );
            }
        }
        if id % 47 == 0 {
            audit_model(&table, &live, &retired);
        }
    }
    audit_model(&table, &live, &retired);
}

#[test]
fn paired_borrows_preserve_input_order_and_reject_a_stale_generation_at_either_position() {
    let a = model();
    let mut table = SlotMap::<u32, _>::new_in(&a);
    let first = table.try_insert(10).expect("valid test fixture");
    let old = table.try_insert(20).expect("valid test fixture");
    assert_eq!(table.remove(old), Some(20));
    let second = table.try_insert(30).expect("valid test fixture");
    for ([x, y], error) in [
        ([old, old], MissingKey::First),
        ([second, old], MissingKey::Second),
        ([old, second], MissingKey::First),
        ([first, old], MissingKey::Second),
    ] {
        assert_eq!(table.get_pair_mut(x, y).err(), Some(error));
    }
    match table
        .get_pair_mut(second, second)
        .expect("valid test fixture")
    {
        SlotPairMut::One(one) => *one += 1,
        SlotPairMut::Two(..) => panic!("one physical value"),
    }
    for (x, y) in [(second, first), (first, second)] {
        match table.get_pair_mut(x, y).expect("valid test fixture") {
            SlotPairMut::Two(left, right) => {
                *left *= 2;
                *right += 1;
            }
            SlotPairMut::One(_) => panic!("distinct physical values"),
        }
    }
    assert_eq!(table.get(first), Some(&22));
    assert_eq!(table.get(second), Some(&63));
    let mut other = SlotMap::<u32, _>::new_in(&a);
    let [_, _, outside] = [0, 1, 2].map(|v| other.try_insert(v).expect("foreign key"));
    for ([x, y], error) in [
        ([first, outside], MissingKey::Second),
        ([outside, first], MissingKey::First),
        ([old, outside], MissingKey::First),
    ] {
        assert_eq!(table.get_pair_mut(x, y).err(), Some(error));
    }
}
