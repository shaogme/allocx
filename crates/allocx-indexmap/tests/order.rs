use allocx_bench::HostSystem;
use allocx_indexmap::{IndexMap, IndexSet, InsertOutcome, SetInsertOutcome};
use core::{
    hash::{BuildHasherDefault, Hash, Hasher},
    ptr::from_ref,
};
use indexmap::IndexMap as Upstream;
use std::hash::DefaultHasher;

type Build = BuildHasherDefault<DefaultHasher>;

#[derive(Default)]
struct ConstantHasher;

impl Hasher for ConstantHasher {
    fn finish(&self) -> u64 {
        1
    }

    fn write(&mut self, _: &[u8]) {}
}

#[derive(Debug)]
struct Representative {
    id: u32,
    note: &'static str,
}

impl Hash for Representative {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl PartialEq for Representative {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for Representative {}

#[test]
fn first_key_representative_survives_duplicate_and_a_rank_is_not_a_key() {
    let mut map = IndexMap::with_hasher_in(Build::default(), HostSystem);
    let key = Representative {
        id: 44,
        note: "original",
    };
    let duplicate = Representative {
        id: 44,
        note: "second",
    };
    assert_eq!(
        map.try_insert(key, 9).expect("first"),
        InsertOutcome::Inserted { rank: 0 }
    );
    match map.try_insert(duplicate, 27).expect("replace") {
        InsertOutcome::Replaced {
            rank,
            previous_value,
            unused_key,
        } => {
            assert_eq!([rank, previous_value], [0, 9]);
            assert_eq!(unused_key.note, "second");
        }
        _ => panic!("the equivalent key should already exist"),
    }
    assert_eq!(
        map.get_at(0).map(|(k, v)| (k.note, *v)),
        Some(("original", 27))
    );

    let mut ints = IndexMap::with_hasher_in(Build::default(), HostSystem);
    ints.try_insert(1_usize, 5).expect("rank 0");
    ints.try_insert(0, 17).expect("rank 1");
    assert_eq!(ints.get(&0), Some(&17));
    assert_eq!(ints.get_at(0), Some((&1, &5)));
    assert_eq!(ints.rank_of(&0), Some(1));
}

#[test]
fn borrow_key_mutate_value_and_compare_order_explicitly() {
    let mut a = IndexMap::with_hasher_in(Build::default(), HostSystem);
    let mut b = IndexMap::with_hasher_in(Build::default(), HostSystem);
    a.try_extend(&mut [(String::from("b"), 0), (String::from("a"), 2)].into_iter())
        .expect("a");
    b.try_extend(&mut [(String::from("a"), 2), (String::from("b"), 1)].into_iter())
        .expect("b");
    *a.get_mut("b").expect("borrowed str") += 1;
    assert!(a == b);
    assert!(!a.ordered_eq(&b));
    for (_, value) in &mut a {
        *value *= 2;
    }
    let mut iter = a.iter_mut();
    let (a_key, first) = iter.next().expect("front");
    let (b_key, last) = iter.next_back().expect("back");
    *first += 1;
    *last += 1;
    assert_eq!((a_key.as_str(), b_key.as_str()), ("b", "a"));
    assert!(iter.next().is_none());
    assert_eq!(a.values().copied().collect::<Vec<_>>(), [3, 5]);
}

#[test]
fn set_deletion_explicitly_distinguishes_shift_and_swap() {
    let mut a = IndexSet::with_hasher_in(Build::default(), HostSystem);
    let mut b = IndexSet::with_hasher_in(Build::default(), HostSystem);
    a.try_extend(&mut [1, 2, 3].into_iter()).expect("a");
    b.try_extend(&mut [1, 2, 3].into_iter()).expect("b");
    assert_eq!(
        a.try_insert(2).expect("duplicate"),
        SetInsertOutcome::Present {
            rank: 1,
            unused_key: 2
        }
    );
    assert_eq!(a.shift_remove_key(&1), Some(1));
    assert_eq!(b.swap_remove_at(0), Some(1));
    assert!(a == b);
    assert!(!a.ordered_eq(&b));
    a.try_insert(1).expect("reappend");
    assert_eq!(a.iter().copied().collect::<Vec<_>>(), [2, 3, 1]);
    assert_eq!(b.into_iter().collect::<Vec<_>>(), [3, 2]);
}

#[test]
fn constant_hash_mixed_edits_match_dense_oracle_and_upstream() {
    let h = BuildHasherDefault::<ConstantHasher>::default();
    let mut map = IndexMap::with_hasher_in(h.clone(), HostSystem);
    let mut upstream = Upstream::with_hasher(h);
    let mut expected = Vec::new();
    for key in 0..39_u32 {
        map.try_insert(key, key * 2).expect("multiple groups");
        upstream.insert(key, key * 2);
        expected.push((key, key * 2));
    }
    let mut state = 19_u64;
    let rounds = if cfg!(miri) { 72 } else { 4096 };
    for round in 0..rounds {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let key = (state >> 48) as u32 % 91;
        let lookup = expected.iter().position(|(k, _)| *k == key);
        let rank = (state >> 35) as usize % (expected.len() + 1);
        match (state >> 61) as u8 {
            0..=2 => {
                let value = round * 3 + 4;
                let (at, old) = upstream.insert_full(key, value);
                match lookup {
                    Some(i) => {
                        let previous_value = expected[i].1;
                        expected[i].1 = value;
                        assert_eq!((at, old), (i, Some(previous_value)));
                        assert_eq!(
                            map.try_insert(key, value).expect("replace"),
                            InsertOutcome::Replaced {
                                rank: i,
                                unused_key: key,
                                previous_value
                            }
                        );
                    }
                    None => {
                        let rank = expected.len();
                        assert_eq!((at, old), (rank, None));
                        assert_eq!(
                            map.try_insert(key, value).expect("append"),
                            InsertOutcome::Inserted { rank }
                        );
                        expected.push((key, value));
                    }
                }
            }
            3 => {
                let removed = lookup.map(|i| expected.remove(i));
                assert_eq!(map.shift_remove_key(&key), removed);
                assert_eq!(upstream.shift_remove_entry(&key), removed);
            }
            4 => {
                let removed = (rank < expected.len()).then(|| expected.swap_remove(rank));
                assert_eq!(map.swap_remove_at(rank), removed);
                assert_eq!(upstream.swap_remove_index(rank), removed);
            }
            5 if !expected.is_empty() => {
                let end = expected.len() - 1;
                if rank == expected.len() {
                    assert_eq!(map.swap_ranks(rank, end).expect_err("bad rank").rank, rank);
                } else {
                    expected.swap(rank, end);
                    map.swap_ranks(rank, end).expect("swap");
                    upstream.swap_indices(rank, end);
                }
            }
            6 => assert_eq!(map.rank_of(&key), lookup),
            _ => assert_eq!(
                map.get_at(rank).map(|(k, v)| (*k, *v)),
                expected.get(rank).copied()
            ),
        }
        assert!(
            map.iter()
                .map(|(&k, &v)| (k, v))
                .eq(expected.iter().copied())
        );
        assert!(map.iter().eq(upstream.iter()));
        // Miri still checks the complete ordered iterator every step.
        // Rechecking every collision-chain lookup on every step is cubic
        // in this oracle; sample the redundant sweeps only under Miri.
        if !cfg!(miri) || round % 9 == 0 {
            for (rank, (k, v)) in expected.iter().enumerate() {
                assert_eq!(map.rank_of(k), Some(rank));
                assert_eq!(map.get(k), Some(v));
            }
        }
        if round % 103 == 102 {
            map.clear();
            upstream.clear();
            expected.clear();
        }
    }
}

#[test]
fn zero_sized_and_overaligned_payloads_have_valid_capacity() {
    #[derive(Debug, PartialEq, Eq)]
    #[repr(align(128))]
    struct Wide([u8; 9]);
    let mut m = IndexMap::with_hasher_in(Build::default(), HostSystem);
    assert!(m.is_empty());
    m.try_insert(1_u8, Wide([4; 9])).expect("aligned");
    for i in 2..29_u8 {
        m.try_insert(i, Wide([i; 9])).expect("grow");
    }
    let addr = from_ref(m.get(&1).expect("value")).addr();
    assert_eq!(addr % 128, 0);
    assert_eq!(m.swap_remove_at(0), Some((1, Wide([4; 9]))));
    assert_eq!(m.get_at(0), Some((&28, &Wide([28; 9]))));

    let mut z = IndexSet::with_hasher_in(Build::default(), HostSystem);
    z.try_insert(()).expect("ZST identity");
    assert!(z.storage_stats().entry_requested_bytes != 0);
    assert!(z.insertion_capacity() < usize::MAX);
    assert!(z.try_reserve(usize::MAX).is_err());
    assert_eq!(z.get_at(0), Some(&()));
}

#[cfg(feature = "panic-api")]
#[test]
fn convenience_uses_only_explicitly_selected_default_types() {
    let mut map: IndexMap<u32, u32, HostSystem, Build> = [(1, 7), (2, 8)].into_iter().collect();
    map.extend([(1, 9), (4, 2)]);
    let set: IndexSet<u32, HostSystem, Build> = [3, 3, 7].into_iter().collect();
    assert_eq!(
        map.into_iter().collect::<Vec<_>>(),
        [(1, 9), (2, 8), (4, 2)]
    );
    assert_eq!(set.iter().copied().collect::<Vec<_>>(), [3, 7]);
}

#[test]
fn bulk_repair_and_fallible_entry_match_an_ordered_sequence() {
    use allocx_indexmap::Entry;
    let mut map =
        IndexMap::with_hasher_in(BuildHasherDefault::<ConstantHasher>::default(), HostSystem);
    let mut model = Vec::<(u32, u32)>::new();
    let mut stream = 0x104c_11db_7e13_057b_u64;
    for round in 0..if cfg!(miri) { 3 } else { 96 } {
        // Each round crosses a group boundary even immediately after a full drain.
        for _ in 0..32 {
            stream = stream.wrapping_mul(6364136223846793005).wrapping_add(1);
            let key = (stream >> 32) as u32 % 53;
            let value = key ^ round;
            match map.try_entry(key).expect("prepare one") {
                Entry::Occupied(mut slot) => {
                    let rank = model.iter().position(|&(k, _)| k == key).expect("existing");
                    assert_eq!(slot.rank(), rank);
                    *slot.get_mut() = value;
                    model[rank].1 = value;
                }
                Entry::Vacant(slot) => {
                    assert!(model.iter().all(|&(k, _)| k != key));
                    assert_eq!(slot.rank(), model.len());
                    slot.insert(value);
                    model.push((key, value));
                }
            }
        }
        let n = model.len();
        let rank = (stream >> 49) as usize % n;
        assert!(map.drain_range(rank..usize::MAX).is_err());
        assert_eq!(
            map.swap_ranks(n, n + 1)
                .expect_err("both out of range")
                .rank,
            n
        );
        assert_eq!(map.swap_remove_at(rank), Some(model.swap_remove(rank)));
        let k = model[0].0;
        let removed = map.shift_remove_full(&k).expect("shift");
        assert_eq!(removed.rank, 0);
        assert_eq!(removed.item, model.remove(0));
        let end = model.len() / 2;
        let start = end / 3;
        assert!(
            map.drain_range(start..end)
                .expect("valid")
                .eq(model.drain(start..end))
        );
        map.retain(|key, v| {
            *v ^= round;
            (key + round) % 5 != 0
        });
        model.retain_mut(|(key, v)| {
            *v ^= round;
            (*key + round) % 5 != 0
        });
        if round % 2 == 0 {
            map.compact_tombstones();
        }
        if round % 3 == 0 {
            map.try_shrink_to(model.len() + 1)
                .expect("shrink within domain");
        }
        assert!(map.iter().map(|(&k, &v)| (k, v)).eq(model.iter().copied()));
        for (rank, (k, v)) in model.iter().enumerate() {
            let entry = map.get_full(k).expect("unique lookup");
            assert_eq!((entry.rank, entry.item), (rank, (k, v)));
        }
        if round % 11 == 10 {
            assert!(map.drain_all().eq(model.drain(..)));
        }
    }
}

#[test]
fn vacant_probe_finds_late_matches_before_reusing_tombstones_or_early_empty_lanes() {
    let (slots, filled) = if cfg!(miri) { (64, 48) } else { (1024, 880) };
    let builder = BuildHasherDefault::<ConstantHasher>::default();
    let mut map = IndexMap::try_with_capacity_and_hasher_in(slots - slots / 8, builder, HostSystem)
        .expect("enough room for two fresh entries after restoring both tombstones");
    let mut model: Vec<_> = (0..filled).map(|key| (key, key + 1)).collect();
    for (rank, &(key, value)) in model.iter().enumerate() {
        assert_eq!(
            map.try_insert(key, value).expect("reserved"),
            InsertOutcome::Inserted { rank }
        );
    }
    assert_eq!(map.storage_stats().directory_slots, slots);
    // Both erased lanes were in the first full group. A later probe may
    // remember a reusable tombstone, but must still search subsequent groups.
    for key in [0, 1] {
        assert_eq!(map.swap_remove_key(&key), Some(model.swap_remove(key)));
    }
    assert_eq!(map.storage_stats().tombstones, 2);
    let late = filled - 3;
    let rank = model
        .iter()
        .position(|&(key, _)| key == late)
        .expect("late key");
    let previous_value = model[rank].1;
    model[rank].1 = filled + 4;
    assert_eq!(
        map.try_insert(late, filled + 4).expect("replace"),
        InsertOutcome::Replaced {
            rank,
            unused_key: late,
            previous_value
        }
    );
    assert_eq!(map.storage_stats().tombstones, 2);
    for offset in 0..2 {
        let key = filled + offset;
        assert_eq!(
            map.try_insert(key, key + 1).expect("reuse"),
            InsertOutcome::Inserted { rank: model.len() }
        );
        model.push((key, key + 1));
        assert_eq!(map.storage_stats().tombstones, 1 - offset);
    }
    for key in filled + 2..filled + 4 {
        assert_eq!(
            map.try_insert(key, key + 1).expect("append"),
            InsertOutcome::Inserted { rank: model.len() }
        );
        model.push((key, key + 1));
    }
    // The first of those two entries occupied the first lane of the final,
    // partially occupied group. Its deletion leaves EMPTY before the live tag.
    let first = filled + 2;
    let rank = model
        .iter()
        .position(|&(key, _)| key == first)
        .expect("new group");
    assert_eq!(map.shift_remove_key(&first), Some(model.remove(rank)));
    assert_eq!(map.storage_stats().tombstones, 0);
    let last = filled + 3;
    let rank = model.len() - 1;
    assert_eq!(map.rank_of(&last), Some(rank));
    assert_eq!(
        map.try_insert(last, filled + 5).expect("replace"),
        InsertOutcome::Replaced {
            rank,
            unused_key: last,
            previous_value: model[rank].1
        }
    );
    model[rank].1 = filled + 5;
    assert_eq!(map.storage_stats().directory_slots, slots);
    assert!(map.iter().map(|(&k, &v)| (k, v)).eq(model.iter().copied()));
    for (rank, (key, value)) in model.iter().enumerate() {
        assert_eq!(map.rank_of(key), Some(rank));
        assert_eq!(map.get(key), Some(value));
        assert_eq!(map.get_at(rank), Some((key, value)));
    }
    for key in [0, 1, first] {
        assert_eq!(map.get(&key), None);
        assert_eq!(map.rank_of(&key), None);
    }
}
