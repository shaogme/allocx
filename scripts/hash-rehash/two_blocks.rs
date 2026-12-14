//! Tests for two-block.patch, not for the production scratch protocol.
use std::{
    cell::Cell,
    fmt::Debug,
    hash::{BuildHasherDefault, DefaultHasher, Hash},
    ptr,
};

use allocx_core::{AllocError, ReserveError};
use allocx_hash::{Backend, HashMap, HashSet, Swiss, TphtChained};
use allocx_quota::{Quota, QuotaLimits};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

type Build = BuildHasherDefault<DefaultHasher>;

#[derive(Debug)]
#[repr(align(128))]
struct Aligned<'a>(&'a Cell<usize>, u16);

impl Drop for Aligned<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

fn model() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: if cfg!(miri) { 1 << 16 } else { 8 << 20 },
        max_alignment: 4096,
        max_metadata_records: 8,
    })
    .expect("model")
}

fn budget<B: Backend<u64>>() {
    let m = model();
    let quota = Quota::new(&m, QuotaLimits::new(usize::MAX, 2));
    let gate = FaultInjectingAllocator::new(&quota, None);
    let mut map = HashMap::<_, _, _, _, B>::with_hasher_in(Build::default(), &gate);
    let drops = Cell::new(0);
    for i in 0..6 {
        map.try_insert(i, Aligned(&drops, i as u16))
            .expect("insert");
    }
    let before = map.diagnostics().bytes;
    map.try_reserve(map.capacity())
        .expect("two-block expansion");
    let after = map.diagnostics().bytes;
    assert_eq!(m.inspect_stats().peak_live_bytes(), Some(before + after));
    assert_eq!(m.inspect_stats().live_requested_bytes(), Some(after));
    assert_eq!(gate.requests_seen(), 2);
    assert_eq!(drops.get(), 0);
    for i in 0..6 {
        assert_eq!(map.get(&i).expect("owner").1, i as u16);
    }
    drop(map);
    assert_eq!(drops.get(), 6);
    let mut set = HashSet::<_, _, _, B>::with_hasher_in(Build::default(), &gate);
    for i in 0..6 {
        set.try_insert(i).expect("insert");
    }
    set.try_reserve(set.capacity())
        .expect("two-block expansion");
    assert_eq!(gate.requests_seen(), 4);
    for i in 0..6 {
        assert!(set.contains(&i));
    }
    drop(set);
    assert_eq!(m.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn two_blocks_for_both_backends() {
    budget::<Swiss>();
    budget::<TphtChained>();
}

#[test]
fn unaligned_payload_in_either_array() {
    let m = model();
    let q = Quota::new(&m, QuotaLimits::new(usize::MAX, 2));
    let mut map = HashMap::<_, _, _, _>::with_hasher_in(Build::default(), &q);
    for i in 0..14u8 {
        map.try_insert(i, [i, i, i]).expect("value storage");
    }
    map.try_reserve(20).expect("grow");
    for i in 0..14 {
        assert_eq!(map.get(&i), Some(&[i; 3]));
    }
    drop(map);
    let mut set = HashSet::<_, _, _>::with_hasher_in(Build::default(), &q);
    for i in 0..14u8 {
        set.try_insert([i; 3]).expect("key storage");
    }
    set.try_reserve(20).expect("grow");
    for i in 0..14 {
        assert!(set.contains(&[i; 3]));
    }
}

fn fallback<K: Hash + Eq + Debug, V: Debug>(key: K, value: V, blocks: usize) {
    let m = model();
    let q = Quota::new(&m, QuotaLimits::new(usize::MAX, blocks));
    let gate = FaultInjectingAllocator::new(&q, None);
    let mut map = HashMap::<_, _, _, _>::with_hasher_in(Build::default(), &gate);
    map.try_insert(key, value).expect("initial");
    let before = ptr::from_ref(map.values().next().expect("owner"));
    let old = map.diagnostics().bytes;
    let result = map.try_reserve(14);
    if blocks == 2 {
        assert_eq!(
            result,
            Err(ReserveError::Alloc(AllocError::quota_exceeded()))
        );
        assert_eq!(
            before,
            ptr::from_ref(map.values().next().expect("unchanged"))
        );
        assert_eq!(map.capacity(), 14);
    } else {
        result.expect("third request available");
        let peak = old + map.diagnostics().bytes + 2;
        assert_eq!(m.inspect_stats().peak_live_bytes(), Some(peak));
    }
    assert_eq!(gate.requests_seen(), 3);
    assert_eq!(map.len(), 1);
    drop(map);
    assert_eq!(m.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn separate_arrays_smaller_than_an_index_need_the_third_block() {
    for blocks in [2, 3] {
        fallback(42u8, 10u8, blocks);
        fallback((), (), blocks);
    }
}

#[cfg(not(miri))]
#[test]
fn source_width_controls_fallback() {
    let m = model();
    let q = Quota::new(&m, QuotaLimits::new(usize::MAX, 2));
    let gate = FaultInjectingAllocator::new(&q, None);
    let mut map = HashMap::<_, _, _, _>::with_hasher_in(Build::default(), &gate);
    map.try_insert(1u8, [2u8; 3]).expect("insert");
    map.try_reserve(57_344).expect("source slots fit u16");
    assert_eq!(map.diagnostics().slots, 131_072);
    assert_eq!(gate.requests_seen(), 2);
    // K and V together would fit u32, but neither field does on its own.
    let err = map.try_shrink_to_fit().expect_err("must use H1");
    assert_eq!(err, ReserveError::Alloc(AllocError::quota_exceeded()));
    assert_eq!(gate.requests_seen(), 4);
    assert_eq!(map.diagnostics().slots, 131_072);
    assert_eq!(map.get(&1), Some(&[2; 3]));
}

#[cfg(not(miri))]
#[test]
fn exact_swiss_peak_or_rollback() {
    const PEAK: usize = 3_342_336;
    for bytes in [PEAK - 1, PEAK] {
        let m = model();
        let q = Quota::new(&m, QuotaLimits::new(bytes, 2));
        let gate = FaultInjectingAllocator::new(&q, None);
        let mut map = HashMap::<u64, u64, _, _>::with_hasher_in(Build::default(), &gate);
        map.try_reserve(57_344).expect("initial");
        for i in 0..57_344 {
            map.try_insert(i, i).expect("fill");
        }
        let before = ptr::from_ref(map.get(&0).expect("first"));
        let result = map.try_insert(57_344, 57_344);
        if bytes == PEAK {
            result.expect("exact budget");
            assert_eq!(m.inspect_stats().peak_live_bytes(), Some(PEAK));
            assert_eq!(map.diagnostics().bytes, 2_228_224);
            assert_eq!(map.len(), 57_345);
        } else {
            let err = result.expect_err("one byte short");
            assert_eq!(
                err.error(),
                ReserveError::Alloc(AllocError::quota_exceeded())
            );
            assert_eq!(err.into_inputs(), (57_344, 57_344));
            assert_eq!(map.len(), 57_344);
            assert_eq!(before, ptr::from_ref(map.get(&0).expect("first")));
        }
        assert_eq!(gate.requests_seen(), 2);
        for i in 0..map.len() as u64 {
            assert_eq!(map.get(&i), Some(&i));
        }
        drop(map);
        assert_eq!(m.inspect_stats().live_blocks(), Some(0));
    }
}
