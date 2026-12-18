use allocx_btree::{
    BTreeMap as OrderedBTreeMap, BTreeSet as OrderedBTreeSet, Classic, Entry,
    MapTryFromIterError as OrderedMapTryFromIterError,
    SetTryFromIterError as OrderedSetTryFromIterError,
};

use allocx_core::{
    AllocError, AllocGoal, Allocate, LiveBlock, Release, ReserveError, TryFromIterIn,
};
use allocx_testkit::{ModelAllocator, ModelConfig};
use core::{
    cell::Cell,
    ops::{Bound, RangeBounds},
};

#[cfg(feature = "panic-api")]
use allocx_btree::InsertOutcome;
#[cfg(feature = "panic-api")]
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    panic::{AssertUnwindSafe, catch_unwind},
    vec,
};

type BTreeMap<K, V, A> = OrderedBTreeMap<K, V, A, Classic>;
type BTreeSet<K, A> = OrderedBTreeSet<K, A, Classic>;
type MapTryFromIterError<I, K, V, A> = OrderedMapTryFromIterError<I, K, V, A, Classic>;
type SetTryFromIterError<I, K, A> = OrderedSetTryFromIterError<I, K, A, Classic>;

fn allocator_with_records(max_metadata_records: usize) -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 32_768,
        max_alignment: 64,
        max_metadata_records,
    })
    .expect("model allocator setup")
}

struct DefaultAllocator(ModelAllocator);

impl Default for DefaultAllocator {
    fn default() -> Self {
        Self(allocator_with_records(1))
    }
}

// SAFETY: The wrapped domain handles the original request without translation.
unsafe impl Allocate for DefaultAllocator {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.0.try_allocate(goal)
    }
}

// SAFETY: Releases are forwarded to the exact domain used for allocation.
unsafe impl Release for DefaultAllocator {
    unsafe fn release(&self, block: LiveBlock) {
        // SAFETY: The map releases each block with the exact request from this wrapped domain.
        unsafe { self.0.release(block) };
    }
}

#[test]
fn default_builders_and_explicit_domains_have_the_same_value_semantics() {
    let domain = allocator_with_records(16);
    let Ok(map) = BTreeMap::<_, _, DefaultAllocator>::try_from_iter([(2, 2), (1, 1), (2, 22)])
    else {
        panic!("small default map")
    };
    let Ok(other) = BTreeMap::try_from_iter_with_backend_in([(1, 1), (2, 22)], &domain) else {
        panic!("small borrowed map")
    };
    assert_eq!(map, other);
    assert!(other <= map);
    let Ok(set) = BTreeSet::<_, DefaultAllocator>::try_from_iter([2, 1, 2]) else {
        panic!("small default set")
    };
    let Ok(other) = BTreeSet::try_from_iter_with_backend_in([1, 2], &domain) else {
        panic!("small borrowed set")
    };
    assert_eq!(set, other);
    assert!(set.is_subset(&other));
    assert!(set.intersection(&other).copied().eq([1, 2]));
}

#[test]
#[cfg(feature = "panic-api")]
fn entry_api_reuses_lookup_for_vacant_and_occupied_entries() {
    let mut map = BTreeMap::with_backend_in(allocator_with_records(16));
    for key in 0..64 {
        assert!(matches!(
            map.try_insert(key, key * 10),
            Ok(InsertOutcome::Inserted)
        ));
    }

    match map.try_entry(20).expect("occupied lookup") {
        Entry::Occupied(mut entry) => {
            assert_eq!(*entry.key(), 20);
            assert_eq!(*entry.get(), 200);
            assert_eq!(entry.insert(201), 200);
            *entry.get_mut() += 1;
        }
        Entry::Vacant(_) => panic!("existing entry was reported vacant"),
    }

    match map.try_entry(64).expect("vacant lookup") {
        Entry::Vacant(entry) => assert_eq!(*entry.insert(640), 640),
        Entry::Occupied(_) => panic!("absent entry was reported occupied"),
    }
    assert_eq!(map.get(&20), Some(&202));
    assert_eq!(map.get(&64), Some(&640));
    assert_eq!(
        *map.try_entry(20)
            .expect("occupied lookup")
            .or_insert_with(|| panic!("occupied defaults must stay lazy")),
        202
    );
    assert_eq!(
        *map.try_entry(65).expect("vacant lookup").or_insert(650),
        650
    );
    assert_eq!(
        *map.try_entry(66)
            .expect("vacant lookup")
            .or_insert_with(|| 660),
        660
    );
    assert_eq!(*map.try_entry(67).expect("vacant lookup").or_default(), 0);
    assert_eq!(map.len(), 68);
}

#[test]
fn entry_and_bulk_build_errors_preserve_the_failed_input_and_remainder() {
    let mut map = BTreeMap::with_backend_in(allocator_with_records(1));
    let mut capacity = 0;
    while map.try_insert(capacity, capacity).is_ok() {
        capacity += 1;
    }
    let entry = map
        .try_entry(capacity)
        .expect("vacant lookup does not allocate");
    let error = match entry {
        Entry::Vacant(entry) => match entry.try_insert(capacity) {
            Ok(_) => panic!("a second node is unavailable"),
            Err(error) => error,
        },
        Entry::Occupied(_) => panic!("absent entry was reported occupied"),
    };
    assert_eq!(error.into_inputs(), (capacity, capacity));
    assert_eq!(map.len(), capacity as usize);
    assert!(!map.contains_key(&capacity));

    let error = BTreeMap::try_from_iter_with_backend_in(
        (0..capacity + 6).map(|key| (key, key * 2)),
        allocator_with_records(1),
    )
    .expect_err("the first leaf split cannot be reserved");
    let parts: MapTryFromIterError<_, _, _, _> = error;
    let mut parts = parts.into_parts();
    assert_eq!(parts.error, error_kind());
    assert_eq!(parts.partial.len(), capacity as usize);
    assert_eq!(parts.failed, (capacity, capacity * 2));
    assert_eq!(
        parts.remaining.next(),
        Some((capacity + 1, (capacity + 1) * 2))
    );

    let error = BTreeSet::try_from_iter_with_backend_in(0..capacity + 6, allocator_with_records(1))
        .expect_err("the first set leaf split cannot be reserved");
    let parts: SetTryFromIterError<_, _, _> = error;
    let mut parts = parts.into_parts();
    assert_eq!(parts.error, error_kind());
    assert_eq!(parts.partial.len(), capacity as usize);
    assert_eq!(parts.failed, capacity);
    assert_eq!(parts.remaining.next(), Some(capacity + 1));
}

fn error_kind() -> ReserveError {
    ReserveError::Alloc(AllocError::metadata_exhausted())
}

#[test]
fn map_retain_and_extract_if_mutate_without_losing_order() {
    let mut map = BTreeMap::with_backend_in(allocator_with_records(256));
    for key in 0..140 {
        map.try_insert(key, key * 10).expect("map insertion");
    }

    map.retain(|key, value| {
        *value += 1;
        key % 3 != 0
    });
    assert!(
        map.iter()
            .all(|(key, value)| key % 3 != 0 && *value == key * 10 + 1)
    );

    let extracted: Vec<_> = map
        .extract_if(|key, value| {
            *value += 5;
            key % 5 == 1
        })
        .collect();
    assert!(
        extracted
            .iter()
            .all(|(key, value)| key % 5 == 1 && *value == key * 10 + 6)
    );
    assert!(
        map.iter()
            .all(|(key, value)| key % 5 != 1 && *value == key * 10 + 6)
    );
}

#[test]
fn set_algebra_and_filtering_match_ordered_set_semantics() {
    let mut left = BTreeSet::with_backend_in(allocator_with_records(16));
    let mut right = BTreeSet::with_backend_in(allocator_with_records(16));
    for value in [1, 3, 5, 7] {
        left.try_insert(value).expect("left insertion");
    }
    for value in [2, 3, 4, 7] {
        right.try_insert(value).expect("right insertion");
    }

    assert_eq!(
        left.union(&right).copied().collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 7]
    );
    assert_eq!(
        left.intersection(&right).copied().collect::<Vec<_>>(),
        [3, 7]
    );
    assert_eq!(left.difference(&right).copied().collect::<Vec<_>>(), [1, 5]);
    assert_eq!(
        left.symmetric_difference(&right)
            .copied()
            .collect::<Vec<_>>(),
        [1, 2, 4, 5]
    );
    assert!(!left.is_subset(&right));
    assert!(!left.is_disjoint(&right));

    left.retain(|value| value % 2 == 1);
    let removed: Vec<_> = left.extract_if(|value| *value >= 5).collect();
    assert_eq!(removed, [5, 7]);
    assert_eq!(left.iter().copied().collect::<Vec<_>>(), [1, 3]);
}

#[test]
#[cfg(feature = "panic-api")]
fn standard_traits_work_with_default_allocator_handles() {
    let mut map = BTreeMap::<i32, i32, DefaultAllocator>::default();
    map.extend([(2, 20), (1, 10), (2, 21)]);
    let collected: BTreeMap<i32, i32, DefaultAllocator> = [(1, 10), (2, 21)].into_iter().collect();
    assert_eq!(map, collected);
    assert_eq!(map[&2], 21);
    assert_eq!(map.iter().collect::<Vec<_>>(), vec![(&1, &10), (&2, &21)]);
    assert!(format!("{map:?}").contains("1: 10"));
    assert!(map <= collected);

    let mut left_hash = DefaultHasher::new();
    let mut right_hash = DefaultHasher::new();
    map.hash(&mut left_hash);
    collected.hash(&mut right_hash);
    assert_eq!(left_hash.finish(), right_hash.finish());

    let set: BTreeSet<i32, DefaultAllocator> = [3, 1, 3, 2].into_iter().collect();
    let mut extended = BTreeSet::<i32, DefaultAllocator>::default();
    extended.extend([1, 2, 3]);
    assert_eq!(set, extended);
    assert_eq!(set.iter().copied().collect::<Vec<_>>(), [1, 2, 3]);
    assert!(format!("{set:?}").contains("1"));
    assert!(set <= extended);
}

#[test]
#[cfg(feature = "panic-api")]
fn panic_api_allocation_failures_unwind_without_corrupting_collections() {
    let mut map = BTreeMap::<i32, i32, DefaultAllocator>::default();
    let mut capacity = 0;
    while map.try_insert(capacity, capacity).is_ok() {
        capacity += 1;
    }
    let vacant = match map.try_entry(capacity).expect("vacant lookup") {
        Entry::Vacant(entry) => entry,
        Entry::Occupied(_) => panic!("missing key was reported as occupied"),
    };
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _ = vacant.insert(capacity);
        }))
        .is_err()
    );
    assert_eq!(map.len(), capacity as usize);
    assert!(!map.contains_key(&capacity));

    let mut extended_map = BTreeMap::<i32, i32, DefaultAllocator>::default();
    let mut extended_capacity = 0;
    while extended_map
        .try_insert(extended_capacity, extended_capacity)
        .is_ok()
    {
        extended_capacity += 1;
    }
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            extended_map.extend([(extended_capacity, extended_capacity)])
        }))
        .is_err()
    );
    assert_eq!(extended_map.len(), extended_capacity as usize);

    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _: BTreeMap<i32, i32, DefaultAllocator> =
                (0..=capacity).map(|key| (key, key)).collect();
        }))
        .is_err()
    );

    let mut extended_set = BTreeSet::<i32, DefaultAllocator>::default();
    let mut set_capacity = 0;
    while extended_set.try_insert(set_capacity).is_ok() {
        set_capacity += 1;
    }
    assert!(catch_unwind(AssertUnwindSafe(|| { extended_set.extend([set_capacity]) })).is_err());
    assert_eq!(extended_set.len(), set_capacity as usize);

    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _: BTreeSet<i32, DefaultAllocator> = (0..=set_capacity).collect();
        }))
        .is_err()
    );
}

#[cfg(feature = "diagnostics")]
#[test]
fn structure_counts_internal_payloads_and_empty_trees() {
    let mut map = BTreeMap::with_backend_in(allocator_with_records(64));
    let mut set = BTreeSet::with_backend_in(allocator_with_records(64));
    assert_eq!(map.diagnostic_structure().node_count, 0);
    for key in 0..136 {
        map.try_insert(key, key).expect("map insertion");
        set.try_insert(key).expect("set insertion");
    }
    let counts = map.diagnostic_structure();
    assert_eq!(counts, set.diagnostic_structure());
    assert_eq!(counts.entries, map.len());
    assert_eq!(
        counts
            .internal_payload
            .as_ref()
            .expect("classic payload")
            .entries
            + counts.leaf_entries,
        map.len()
    );
    assert_eq!(counts.node_count, counts.internal_child_count + 1);
    assert_eq!(
        counts
            .internal_payload
            .as_ref()
            .expect("classic payload")
            .entries,
        counts.internal_child_count - counts.internal_count
    );
    assert_eq!(counts.height, 2);
    assert!(
        counts
            .internal_payload
            .as_ref()
            .expect("classic payload")
            .entries
            > 0
    );
    assert!(
        counts
            .internal_payload
            .as_ref()
            .expect("classic payload")
            .entries
            <= counts
                .internal_payload
                .as_ref()
                .expect("classic payload")
                .capacity
    );
    assert!(counts.leaf_entries <= counts.leaf_capacity);
    set.retain(|k| *k < 4);
    assert_eq!(set.diagnostic_structure().height, 0);
    assert_eq!(set.diagnostic_structure().leaf_entries, 4);
    assert_eq!(set.diagnostic_structure().min_internal_children, 0);
}

struct SingleRead {
    left: Cell<bool>,
    right: Cell<bool>,
}

impl RangeBounds<i32> for &SingleRead {
    fn start_bound(&self) -> Bound<&i32> {
        assert!(!self.left.replace(true));
        Bound::Included(&7)
    }

    fn end_bound(&self) -> Bound<&i32> {
        assert!(!self.right.replace(true));
        Bound::Included(&7)
    }
}

#[test]
fn bounded_range_observes_each_endpoint_once_even_on_an_empty_tree() {
    let mut map = BTreeMap::with_backend_in(allocator_with_records(8));
    for n in [0, 16] {
        for i in 0..n {
            map.try_insert(i, i).expect("grow root");
        }
        let bounds = SingleRead {
            left: Cell::new(false),
            right: Cell::new(false),
        };
        let range = map.try_range_mut(&bounds).expect("valid");
        assert!(bounds.left.get() && bounds.right.get());
        assert_eq!(range.map(|(k, _)| *k).next_back(), (n > 0).then_some(7));
    }
}

#[test]
fn extending_existing_collections_returns_the_rejected_item_after_committing_replacements() {
    let domain = allocator_with_records(1);
    let mut map = BTreeMap::with_backend_in(&domain);
    let mut next = 0_u32;
    while map.try_insert(next, next).is_ok() {
        next += 1;
    }
    assert_ne!(next, 0);
    let mut input = [(0, 1), (0, 2), (next, 3), (next + 1, 4)].into_iter();
    let rejected = map.try_extend(&mut input).expect_err("full leaf");
    assert_eq!(map.get(&0), Some(&2));
    assert_eq!(map.len(), next as usize);
    assert_eq!(rejected.into_value(), (next, 3));
    assert_eq!(input.next(), Some((next + 1, 4)));
    drop(map);

    let mut set = BTreeSet::with_backend_in(&domain);
    let mut next = 0_u32;
    while set.try_insert(next).is_ok() {
        next += 1;
    }
    assert_ne!(next, 0);
    let mut input = [0, 0, next, next + 1].into_iter();
    let rejected = set.try_extend(&mut input).expect_err("full leaf");
    assert_eq!(set.len(), next as usize);
    assert_eq!(rejected.into_value(), next);
    assert_eq!(input.next(), Some(next + 1));
}

#[cfg(feature = "panic-api")]
#[test]
fn standard_extension_uses_the_existing_borrowed_handle() {
    let domain = allocator_with_records(8);
    let mut map = BTreeMap::with_backend_in(&domain);
    let mut set = BTreeSet::with_backend_in(&domain);
    map.extend([(1, 2), (1, 3), (2, 4)]);
    set.extend([1, 1, 2]);
    assert_eq!(map.get(&1), Some(&3));
    assert_eq!(set.len(), 2);
}
