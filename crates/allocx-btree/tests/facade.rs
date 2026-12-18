use core::{cmp::Ordering, num::NonZeroUsize, ops::Bound, ptr::eq};

use allocx_btree::{BPlus, BTreeMap, BTreeSet, Backend, Classic, Entry, InsertOutcome};
use allocx_core::{NewIn, Release, TryFromIterIn};
use allocx_testkit::{
    FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig, TraceEvent,
    TracingAllocator,
};

#[cfg(not(miri))]
use allocx_bench::HostSystem;
#[cfg(not(miri))]
use std::thread;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Role {
    Stored,
    Lower,
    Upper,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Adversarial {
    index: usize,
    role: Role,
    bypass_at: Option<usize>,
}

struct ReversedRange {
    len: usize,
    first: usize,
    last: usize,
    bypass_at: Option<usize>,
}

impl Adversarial {
    fn with_role(index: usize, role: Role) -> Self {
        Self {
            index,
            role,
            bypass_at: None,
        }
    }
}

impl Ord for Adversarial {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.role, other.role) {
            (Role::Lower, Role::Upper) => Ordering::Less,
            (Role::Upper, Role::Lower) => Ordering::Greater,
            (Role::Stored, Role::Upper) if other.bypass_at == Some(self.index) => Ordering::Less,
            (Role::Upper, Role::Stored) if self.bypass_at == Some(other.index) => Ordering::Greater,
            _ => self.index.cmp(&other.index),
        }
    }
}

impl PartialOrd for Adversarial {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn allocator() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 16 * 1024,
        max_alignment: 128,
        max_metadata_records: 32,
    })
    .expect("domain")
}

fn exercise_backend<B: Backend>(a: &dyn Release) {
    let mut map: BTreeMap<u32, u32, _, B> = NewIn::new_in(a);
    assert!(map.is_empty());
    assert!(matches!(map.try_insert(1, 2), Ok(InsertOutcome::Inserted)));
    let Entry::Occupied(entry) = map.try_entry(1).expect("entry") else {
        panic!("existing key");
    };
    *entry.into_mut() += 3;
    let right: BTreeMap<u32, u32, _, B> =
        TryFromIterIn::try_from_iter_in([(1, 7), (2, 8)], a).unwrap_or_else(|_| panic!("build"));
    assert_eq!(right.into_iter().next_back(), Some((2, 8)));
    let mut other = BTreeMap::with_backend_in(a);
    assert!(other.try_insert(1, 10).is_ok());
    assert!(other.try_insert(3, 12).is_ok());
    map.try_append(&mut other).expect("merge");
    assert!(other.is_empty());
    assert_eq!(map.get(&1), Some(&10));
    let suffix = map
        .try_split_off_in(&2, a)
        .unwrap_or_else(|_| panic!("split"));
    assert_eq!(suffix.into_iter().next(), Some((3, 12)));
}

#[test]
fn generic_api_keeps_the_backend_at_every_ownership_boundary() {
    let domain = allocator();
    exercise_backend::<BPlus>(&domain);
    exercise_backend::<Classic>(&domain);
    // A call without a backend annotation must resolve to BPlus.
    let mut default = BTreeMap::new_in(&domain);
    assert!(default.try_insert(1, 10).is_ok());
    let _: &BTreeMap<i32, i32, _, BPlus> = &default;
}

#[test]
fn cross_backend_read_only_set_operations_keep_left_representatives() {
    let domain = allocator();
    let left = BTreeSet::try_from_iter_in([1, 2, 4], &domain).unwrap_or_else(|_| panic!("left"));
    let right: BTreeSet<_, _, Classic> =
        BTreeSet::try_from_iter_with_backend_in([2, 3, 4], &domain)
            .unwrap_or_else(|_| panic!("right"));
    assert_eq!(
        left.union(&right).copied().collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    let visited: Vec<_> = left.intersection(&right).collect();
    assert_eq!(visited, [&2, &4]);
    assert!(eq(visited[0], left.get(&2).expect("left representative")));
    assert_eq!(right.difference(&left).copied().collect::<Vec<_>>(), [3]);
    assert_eq!(
        right
            .symmetric_difference(&left)
            .copied()
            .collect::<Vec<_>>(),
        [1, 3]
    );
    assert!(!left.is_subset(&right));
    assert!(!right.is_disjoint(&left));
}

fn adversarial_tree(
    domain: &ModelAllocator,
    len: usize,
) -> BTreeMap<Adversarial, usize, &ModelAllocator> {
    let mut slots: Vec<_> = (0..len)
        .map(|i| Some((Adversarial::with_role(i, Role::Stored), i)))
        .collect();
    BTreeMap::try_from_sorted_slots_in(&mut slots, domain)
        .unwrap_or_else(|_| panic!("ordered stored entries"))
}

#[test]
fn dishonest_comparison_cannot_construct_reversed_physical_ranges() {
    let domain = allocator();
    for case in [
        ReversedRange {
            len: 14,
            first: 10,
            last: 2,
            bypass_at: None,
        },
        ReversedRange {
            len: 192,
            first: 130,
            last: 10,
            bypass_at: Some(191),
        },
    ] {
        let mut map = adversarial_tree(&domain, case.len);
        let lower = Adversarial::with_role(case.first, Role::Lower);
        let upper = Adversarial {
            index: case.last,
            role: Role::Upper,
            bypass_at: case.bypass_at,
        };
        // The comparison of query endpoints claims this range is valid even
        // though search routes the lower bound after the upper bound.
        assert!(lower < upper);
        let mut range = map.try_range(lower..=upper).expect("logical bounds");
        assert_eq!(range.nth(1), None);
        assert_eq!(range.next_back(), None);
        let mut range = map.try_range_mut(lower..=upper).expect("logical bounds");
        assert_eq!(range.nth_back(1), None);
        assert_eq!(range.nth(usize::MAX), None);
    }
}

#[test]
fn opposite_endpoint_adjustments_cannot_cross_the_same_leaf_link() {
    let domain = allocator();
    let mut map = adversarial_tree(&domain, 128);
    let lower = Adversarial::with_role(63, Role::Lower);
    let upper = Adversarial {
        index: 64,
        role: Role::Upper,
        bypass_at: Some(127),
    };
    // Descents route to adjacent leaves. Both exclusions cross the same link.
    let mut range = map
        .try_range_mut((Bound::Excluded(lower), Bound::Excluded(upper)))
        .expect("bounds");
    assert_eq!(range.next(), None);
    assert_eq!(range.next_back(), None);
}

#[test]
fn mixed_skip_directions_retire_each_mutable_slot_once() {
    let domain = allocator();
    let mut slots: Vec<_> = (0..192).map(|i| Some((i, i))).collect();
    let mut map =
        BTreeMap::try_from_sorted_slots_in(&mut slots, &domain).unwrap_or_else(|_| panic!("bulk"));
    let mut range = map.try_range_mut(60..=130).expect("bounds");
    let (k0, v0) = range.nth(2).expect("62");
    let (k1, v1) = range.nth_back(2).expect("128");
    let (k2, v2) = range.next_back().expect("127");
    let (k3, v3) = range.nth(61).expect("124");
    let (k4, v4) = range.nth_back(1).expect("125");
    assert_eq!(range.next(), None);
    assert_eq!(range.next_back(), None);
    // Keep all projected references live across each step, including Miri.
    for (key, value) in [(k0, v0), (k1, v1), (k2, v2), (k3, v3), (k4, v4)] {
        assert_eq!(key, value);
        *value += 1000;
    }
    for i in [62, 128, 127, 124, 125] {
        assert_eq!(map.get(&i), Some(&(i + 1000)));
    }
}

#[test]
#[cfg(not(miri))]
fn default_bplus_full_leaf_large_values_fit_a_256_kib_stack() {
    thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let source = HostSystem;
            let mut map = BTreeMap::new_in(&source);
            for i in 0..=64_u32 {
                assert!(map.try_insert(i, [i as u8; 4096]).is_ok());
            }
            assert_eq!(map.len(), 65);
            assert!(matches!(
                map.try_insert(33, [123; 4096]),
                Ok(InsertOutcome::Replaced { .. })
            ));
            assert_eq!(map.get(&33).map(|value| value[0]), Some(123));
            let copied = map.try_clone_in(&source).expect("clone");
            assert_eq!(copied.get(&64).map(|value| value[0]), Some(64));
            assert_eq!(map.pop_first().map(|pair| pair.1[0]), Some(0));
        })
        .expect("small-stack worker")
        .join()
        .expect("worker did not overflow");
}

#[test]
fn large_first_insert_has_one_exact_request_and_recovers_both_values() {
    let domain = ModelAllocator::new(ModelConfig {
        region_bytes: 128 * 1024,
        max_alignment: 128,
        max_metadata_records: 4,
    })
    .expect("wide domain");
    let fail = FaultInjectingAllocator::new(&domain, NonZeroUsize::new(1));
    let trace = TracingAllocator::new(fail, 4).expect("trace");
    let mut map = BTreeMap::new_in(&trace);
    let error = map
        .try_insert([3_u8; 1024], [5_u8; 64])
        .expect_err("first reserve fails");
    let (key, value) = error.into_inputs();
    assert_eq!(key, [3; 1024]);
    assert_eq!(value, [5; 64]);
    assert!(map.is_empty());
    assert_eq!(domain.inspect_stats().live_blocks(), Some(0));

    assert!(matches!(
        map.try_insert(key, value),
        Ok(InsertOutcome::Inserted)
    ));
    assert_eq!(map.get(&[3; 1024]), Some(&[5; 64]));
    drop(map);
    let snapshot = trace.try_snapshot().expect("ordered trace");
    let [
        TraceEvent::Allocate {
            request: rejected,
            result: Err(_),
            granted: None,
            ..
        },
        TraceEvent::Allocate {
            request: issued,
            result: Ok(()),
            granted: Some(granted),
            ..
        },
        TraceEvent::Release {
            request: returned,
            granted: Some(returned_len),
            ..
        },
    ] = snapshot.events.as_slice()
    else {
        panic!("one rejected request, one successful retry, one release");
    };
    assert_eq!(rejected, issued);
    assert_eq!(issued, returned);
    assert_eq!(issued.layout().size(), *granted);
    assert_eq!(granted, returned_len);
    assert_eq!(domain.inspect_stats().live_blocks(), Some(0));
}
