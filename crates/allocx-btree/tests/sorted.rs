use std::{num::NonZeroUsize, ptr};

use allocx_btree::{
    BTreeMap as OrderedBTreeMap, BTreeSet as OrderedBTreeSet, Classic, SortedBuildCause,
};

use allocx_core::{AllocError, ReserveError};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

type Map<K, V, A> = OrderedBTreeMap<K, V, A, Classic>;
type Set<K, A> = OrderedBTreeSet<K, A, Classic>;

fn domain() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 262_144,
        max_alignment: 256,
        max_metadata_records: 96,
    })
    .expect("test domain")
}

#[test]
fn every_invalid_slot_precedes_reservation() {
    let actual_domain = domain();
    let allocation = FaultInjectingAllocator::new(&actual_domain, NonZeroUsize::new(1));
    let len = if cfg!(miri) { 4 } else { 66 };
    for index in 0..len {
        let mut input: Vec<_> = (0..len).map(|i| Some(2 * i as isize)).collect();
        for cause in [
            SortedBuildCause::Missing { index },
            SortedBuildCause::Duplicate { index },
            SortedBuildCause::Descending { index },
        ] {
            match cause {
                SortedBuildCause::Missing { .. } => input[index] = None,
                _ if index == 0 => continue,
                SortedBuildCause::Duplicate { .. } => input[index] = input[index - 1],
                _ => input[index] = Some(2 * index as isize - 3),
            }
            let before = input.clone();
            let failure = Set::try_from_sorted_slots_with_backend_in(&mut input, &allocation)
                .expect_err("invalid input");
            assert_eq!(failure.error(), cause);
            assert!(ptr::eq(*failure.allocator(), &allocation));
            assert_eq!(input, before);
        }
    }
    assert_eq!(allocation.requests_seen(), 0);
}

#[test]
fn every_node_failure_returns_allocator_and_untouched_slots() {
    let actual_domain = domain();
    let len = if cfg!(miri) { 65 } else { 257 };
    let mut input: Vec<_> = (0..len).map(|i| Some((i, i * i))).collect();
    let original = input.clone();
    for at in 1..=96 {
        let allocation = FaultInjectingAllocator::new(&actual_domain, NonZeroUsize::new(at));
        match Map::try_from_sorted_slots_with_backend_in(&mut input, allocation) {
            Ok(map) => {
                assert_eq!(map.allocator().requests_seen(), at - 1);
                assert_eq!(map.len(), len);
                assert!(input.iter().all(Option::is_none));
                drop(map);
                assert_eq!(actual_domain.inspect_stats().live_blocks(), Some(0));
                return;
            }
            Err(error) => {
                let (cause, returned) = error.into_parts();
                assert_eq!(
                    cause,
                    SortedBuildCause::Reserve(ReserveError::Alloc(AllocError::exhausted()))
                );
                assert_eq!(returned.requests_seen(), at);
                assert!(ptr::eq(returned.into_inner(), &actual_domain));
                assert_eq!(input, original);
                assert_eq!(actual_domain.inspect_stats().live_blocks(), Some(0));
            }
        }
    }
    panic!("the model must fit every output node");
}

#[test]
fn dense_move_only_overaligned_entries_and_zst_sets() {
    #[repr(align(128))]
    #[derive(Debug, PartialEq, Eq, Clone)]
    struct Wide([u8; 256]);

    #[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
    struct MoveOnly(usize);

    let a = domain();
    let mut slots: Vec<_> = (0..67)
        .map(|i| Some((MoveOnly(i), Wide([i as u8; 256]))))
        .collect();
    let Ok(mut map) = Map::try_from_sorted_slots_with_backend_in(&mut slots, &a) else {
        panic!("dense map")
    };
    let mut range = map
        .try_range_mut(MoveOnly(1)..MoveOnly(66))
        .expect("valid range");
    range.next().expect("front").1.0[0] = 111;
    range.next_back().expect("back").1.0[0] = 222;
    assert_eq!(map.get(&MoveOnly(1)).expect("new value").0[0], 111);
    assert_eq!(map.remove(&MoveOnly(65)).expect("removed value").0[0], 222);
    let mut keys: Vec<_> = (0..129).map(|i| Some(i * 3)).collect();
    let Ok(set) = Set::try_from_sorted_slots_with_backend_in(&mut keys, &a) else {
        panic!("set")
    };
    let copied = set.try_clone_in(&a).expect("set clone");
    assert!(set.iter().eq(copied.iter()));
    let mut entries = set.iter();
    for i in 0..64 {
        assert_eq!(entries.next(), Some(&(i * 3)));
        assert_eq!(entries.next_back(), Some(&((128 - i) * 3)));
    }
    assert_eq!(entries.next(), Some(&(64 * 3)));
    assert_eq!(entries.next_back(), None);
    drop(set);
    drop(copied);
    drop(map);
    let mut zst = [Some(())];
    let Ok(singleton) = Set::try_from_sorted_slots_with_backend_in(&mut zst, &a) else {
        panic!("zst")
    };
    assert_eq!(singleton.first(), Some(&()));
    assert_eq!(zst, [None]);
    drop(singleton);
    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
}
