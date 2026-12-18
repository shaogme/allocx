use std::{
    cell::Cell,
    collections::BTreeMap as Oracle,
    num::NonZeroUsize,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::from_ref,
    sync::atomic::{AtomicUsize, Ordering},
    vec::Vec,
};

use allocx_bench::HostSystem;
use allocx_testkit::{FaultInjectingAllocator, TraceEvent, TracingAllocator};

use crate::{BTreeMap, RunEditError, WindowEdges, plus::tests::Verification};

fn shape(n: i32, lo: i32, hi: i32, replacement: &[i32]) {
    let inputs = (0..n).map(|i| (4 * i, [i; 4]));
    let mut oracle: Oracle<_, _> = inputs.clone().collect();
    let mut build: Vec<_> = inputs.map(Some).collect();
    let mut map = BTreeMap::try_from_sorted_slots_in(&mut build, HostSystem).expect("build");
    let mut slots: Vec<_> = replacement
        .iter()
        .map(|&key| Some((key, [-key; 4])))
        .collect();
    oracle.retain(|&key, _| key < lo || key >= hi);
    oracle.extend(slots.iter().flatten().copied());
    map.try_key_window(&lo, &hi)
        .expect("physical bounds")
        .try_replace(WindowEdges::Neither, &mut slots)
        .expect("local operation");
    assert!(slots.iter().all(Option::is_none));
    Verification::check(&map);
    assert!(map.iter().eq(oracle.iter()));
    assert!(map.iter().rev().eq(oracle.iter().rev()));
    for (key, expected) in oracle.iter().step_by(13) {
        assert_eq!(map.get(key), Some(expected));
    }
    // Changes of path used for this edit must not affect the normal writer.
    assert!(map.try_insert(8 * n + 4, [n; 4]).is_ok());
    assert_eq!(map.remove(&(8 * n + 4)), Some([n; 4]));
    Verification::check(&map);
}

#[test]
fn local_tree_shapes_and_boundaries() {
    // Root leaf split, two full leaves -> three, both directions of borrowing
    // a neighbor, an empty band, root shrink and whole-root retirement.
    shape(64, 4, 8, &[4, 5, 6]);
    shape(128, 252, 260, &[252, 253, 254]);
    shape(193, 4, 384, &[]);
    shape(193, 392, 768, &[410]);
    shape(129, 0, 172, &[]);
    shape(129, 4, 512, &[12]);
    shape(129, 0, 516, &[]);
    if !cfg!(miri) {
        // In the sorted builder, these reach three old internal children
        // below the root. The first cut makes the left parent underfull;
        // the second crosses a parent boundary; the third removes an entire
        // interior subtree while retaining unrelated owning edges.
        shape(8193, 4, 10764, &[12]);
        shape(8193, 10980, 11052, &[11000, 11001]);
        shape(8193, 10804, 22200, &[]);
        shape(8193, 4, 32768, &[4, 5]);
    }
}

#[test]
fn local_tree_neighbors_and_seams_are_checked_before_taking_slots() {
    let mut map = BTreeMap::new_in(HostSystem);
    for key in (0..180).map(|i| 4 * i) {
        map.try_insert(key, key).expect("build");
    }
    let anchor = map.get(&580).map(from_ref);
    let mut bad = [Some((4, 11)), Some((4, 12))];
    assert_eq!(
        map.try_key_window(&4, &8)
            .expect("window")
            .try_replace(WindowEdges::Before, &mut bad),
        Err(RunEditError::KeyOrder)
    );
    assert_eq!(bad, [Some((4, 11)), Some((4, 12))]);
    let mut pair = [Some((5, 11))];
    let edit = map.try_key_window(&4, &8).expect("window");
    assert_eq!(edit.before(), Some((&0, &0)));
    assert_eq!(edit.first(), Some((&4, &4)));
    assert_eq!(edit.last(), Some((&4, &4)));
    assert_eq!(edit.after(), Some((&8, &8)));
    edit.try_replace(WindowEdges::Both, &mut pair)
        .expect("remove three adjacent keys");
    assert_eq!(
        map.keys().take(4).copied().collect::<Vec<_>>(),
        [5, 12, 16, 20]
    );
    assert_eq!(map.get(&580).map(from_ref), anchor);
    Verification::check(&map);
}

#[derive(Debug)]
struct Payload<'a> {
    id: i32,
    panic_at: &'a Cell<Option<i32>>,
}

impl Drop for Payload<'_> {
    fn drop(&mut self) {
        if self.panic_at.get() == Some(self.id) {
            self.panic_at.set(None);
            panic!("retired value");
        }
    }
}

#[test]
fn local_tree_postcommit_unwind_releases_partly_evacuated_hierarchy() {
    let arm = Cell::new(None);
    let trace = TracingAllocator::new(HostSystem, 128).expect("trace");
    let mut values = (0..129)
        .map(|id| Some((id, Payload { id, panic_at: &arm })))
        .collect::<Vec<_>>();
    let mut map = BTreeMap::try_from_sorted_slots_in(&mut values, &trace)
        .map_err(|error| error.error())
        .expect("build");
    for ((lo, hi), panic_at) in [((112, 113), 112), ((12, 100), 44)] {
        arm.set(Some(panic_at));
        let mut slots = [Some((
            lo,
            Payload {
                id: 1000 + lo,
                panic_at: &arm,
            },
        ))];
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                map.try_key_window(&lo, &hi)
                    .expect("window")
                    .try_replace(WindowEdges::Neither, &mut slots)
            }))
            .is_err()
        );
        assert!(slots[0].is_none());
        assert_eq!(map.get(&lo).map(|p| p.id), Some(1000 + lo));
        Verification::check(&map);
    }
    drop(map);
    let trace = trace.try_snapshot().expect("snapshot");
    assert!(!trace.overflowed);
    let mut live = 0;
    for event in trace.events {
        match event {
            TraceEvent::Allocate { result: Ok(()), .. } => live += 1,
            TraceEvent::Release { .. } => live -= 1,
            _ => {}
        }
        assert!(live >= 0);
    }
    assert_eq!(live, 0);
}

static ZERO_DROPS: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
struct ZeroDrop;

impl Drop for ZeroDrop {
    fn drop(&mut self) {
        ZERO_DROPS.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn local_tree_zero_sized_payloads_keep_logical_drop_counts() {
    let mut values = (0..128)
        .map(|id| Some((4 * id, ZeroDrop)))
        .collect::<Vec<_>>();
    let mut map = BTreeMap::try_from_sorted_slots_in(&mut values, HostSystem).expect("build");
    let mut slots = [
        Some((252, ZeroDrop)),
        Some((253, ZeroDrop)),
        Some((254, ZeroDrop)),
    ];
    map.try_key_window(&252, &260)
        .expect("two full leaves")
        .try_replace(WindowEdges::Neither, &mut slots)
        .expect("split into three leaves");
    assert_eq!(map.len(), 129);
    assert_eq!(ZERO_DROPS.load(Ordering::Relaxed), 2);
    Verification::check(&map);
    drop(map);
    assert_eq!(ZERO_DROPS.load(Ordering::Relaxed), 131);
}

#[derive(Debug)]
#[repr(align(128))]
struct AlignedDrop<'a> {
    id: usize,
    drops: &'a Cell<usize>,
}

impl Drop for AlignedDrop<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

#[test]
fn local_tree_aligned_retirement_reserves_before_replacing() {
    let drops = Cell::new(0);
    let allocator = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(2));
    let mut map = BTreeMap::new_in(&allocator);
    map.try_insert(
        2,
        AlignedDrop {
            id: 10,
            drops: &drops,
        },
    )
    .expect("build");
    let mut slots = [Some((
        2,
        AlignedDrop {
            id: 20,
            drops: &drops,
        },
    ))];
    assert!(matches!(
        map.try_key_window(&2, &3)
            .expect("one slot")
            .try_replace(WindowEdges::Neither, &mut slots),
        Err(RunEditError::Reserve(_)),
    ));
    assert_eq!(map.get(&2).map(|v| v.id), Some(10));
    assert_eq!(slots[0].as_ref().map(|(_, v)| v.id), Some(20));
    assert_eq!(drops.get(), 0);
    map.try_key_window(&2, &3)
        .expect("same slot")
        .try_replace(WindowEdges::Neither, &mut slots)
        .expect("retry");
    assert!(slots[0].is_none());
    assert_eq!(allocator.requests_seen(), 3);
    assert_eq!(map.get(&2).map(|v| v.id), Some(20));
    assert_eq!(drops.get(), 1);
    drop(map);
    assert_eq!(drops.get(), 2);
}

#[test]
fn local_tree_repeated_windows_and_ordinary_inserts_match_oracle() {
    let n = if cfg!(miri) { 129 } else { 4_200 };
    let mut values = (0..n).map(|key| Some((4 * key, key))).collect::<Vec<_>>();
    let mut map = BTreeMap::try_from_sorted_slots_in(&mut values, HostSystem).expect("build");
    let mut oracle: Oracle<_, _> = (0..n).map(|key| (4 * key, key)).collect();
    let mut state = 7_u32;
    for step in 0..if cfg!(miri) { 16 } else { 180 } {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let lo = state as usize % (4 * n);
        let hi = lo + 1 + (state.rotate_left(11) as usize % 137);
        let mut slot = [Some((lo, step))];
        map.try_key_window(&lo, &hi)
            .expect("window")
            .try_replace(WindowEdges::Neither, &mut slot)
            .expect("replace");
        oracle.retain(|&key, _| key < lo || key >= hi);
        oracle.insert(lo, step);
        for key in hi..hi + 3 {
            map.try_insert(key, step).expect("insert after window");
            oracle.insert(key, step);
        }
        assert!(map.iter().eq(oracle.iter()));
        Verification::check(&map);
    }
}
