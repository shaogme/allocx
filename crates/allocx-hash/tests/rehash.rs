use std::{
    cell::Cell,
    hash::{BuildHasher, BuildHasherDefault, DefaultHasher, Hasher},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    sync::atomic::{AtomicUsize, Ordering},
};

use allocx_core::Rebuild;
use allocx_hash::{Backend, HashMap, HashSet, Swiss};
use allocx_quota::{Book, BudgetLimits};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

#[cfg(feature = "tpht-chained")]
use allocx_hash::TphtChained;

#[cfg(all(feature = "tpht-chained", feature = "diagnostics", not(miri)))]
use allocx_hash::ChainedConfig;

#[cfg(not(miri))]
use {
    allocx_core::{AllocError, Release, ReserveError},
    allocx_hash::Entry,
    allocx_quota::{Quota, QuotaLimits},
    allocx_testkit::{TraceEvent, TracingAllocator},
    std::mem::align_of,
};

type Build = BuildHasherDefault<DefaultHasher>;

static DROPPED: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Eq, Hash, PartialEq)]
#[repr(align(128))]
struct AlignedZst;

#[derive(Debug)]
struct Owner<'a> {
    id: u64,
    dropped: &'a Cell<u64>,
}

#[derive(Default)]
struct Control {
    stage: Cell<&'static str>,
    position: Cell<usize>,
    called: Cell<usize>,
}

struct Builder<'a>(&'a Control);

struct GuardedHasher<'a> {
    control: &'a Control,
    value: u64,
}

#[cfg(not(miri))]
#[derive(Debug, Eq, PartialEq)]
enum Event {
    Allocate(usize, usize),
    Denied(usize, usize),
    Release(usize, usize),
}

impl Drop for AlignedZst {
    fn drop(&mut self) {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

impl Drop for Owner<'_> {
    fn drop(&mut self) {
        let mask = 1 << self.id;
        let before = self.dropped.get();
        assert_eq!(before & mask, 0, "duplicate owner");
        self.dropped.set(before | mask);
    }
}

impl Control {
    fn check(&self, stage: &str) {
        if self.stage.get() == stage {
            let count = self.called.get() + 1;
            self.called.set(count);
            assert_ne!(count, self.position.get(), "injected {stage}");
        }
    }
}

impl<'a> BuildHasher for Builder<'a> {
    type Hasher = GuardedHasher<'a>;

    fn build_hasher(&self) -> GuardedHasher<'a> {
        self.0.check("build");
        GuardedHasher {
            control: self.0,
            value: 0,
        }
    }
}

impl Hasher for GuardedHasher<'_> {
    fn write(&mut self, bytes: &[u8]) {
        self.write_u64(u64::from_ne_bytes(bytes.try_into().expect("u64 keys")));
    }

    fn write_u64(&mut self, value: u64) {
        self.control.check("write");
        self.value = value;
    }

    fn finish(&self) -> u64 {
        self.control.check("finish");
        self.value
    }
}

impl Drop for GuardedHasher<'_> {
    fn drop(&mut self) {
        self.control.check("drop");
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

fn unwind_at_every_source<B: Backend<u64>>() {
    let model = model();
    let control = Control::default();
    let dropped = Cell::new(0);
    let book = Book::<1>::new(BudgetLimits::unlimited());
    let mut m = HashMap::<_, _, _, _, B, _>::with_budget_in(
        Builder(&control),
        &model,
        book.bind::<Rebuild>().expect("owner"),
    );
    for id in 0..6 {
        m.try_insert(
            id,
            Owner {
                id,
                dropped: &dropped,
            },
        )
        .expect("fill");
    }
    let cap = m.capacity();
    let metadata = book.snapshot().metadata().held;
    assert!(metadata > 0);
    let first = ptr::from_ref(m.get(&0).expect("first"));
    for stage in ["build", "write", "finish", "drop"] {
        for position in 1..=m.len() {
            control.stage.set(stage);
            control.position.set(position);
            control.called.set(0);
            let panic = catch_unwind(AssertUnwindSafe(|| m.try_reserve(cap)));
            control.stage.set("");
            assert!(panic.is_err());
            assert_eq!(control.called.get(), position);
            #[cfg(all(feature = "inspect-ext", feature = "diagnostic-events"))]
            {
                use allocx_core::{
                    InspectOutput,
                    diagnostics::{DiagnosticRequest, Reading::Exact},
                };
                use allocx_hash::diag::{COMPLETED, HELD_PEAK, PLAN_PEAK};
                let defs = [PLAN_PEAK, HELD_PEAK, COMPLETED];
                let mut nodes = [None];
                let mut rows = [None; 3];
                let mut out = InspectOutput::with_diagnostics(
                    &mut nodes,
                    &mut [],
                    &mut rows,
                    DiagnosticRequest::selected(&defs),
                )
                .expect("out");
                out.capture(&m);
                let peak = model.inspect_stats().peak_live_bytes().expect("held");
                for (def, val) in [(&PLAN_PEAK, peak), (&HELD_PEAK, peak), (&COMPLETED, 0)] {
                    assert!(
                        out.diagnostics()
                            .iter()
                            .flatten()
                            .any(|r| r.def == def && r.value == Exact(val)),
                        "{def:?} got {:?}",
                        out.diagnostics()
                    );
                }
            }
            let state = book.snapshot();
            assert!(!state.corrupt());
            assert_eq!(state.transient().charged, 0);
            assert_eq!(state.metadata().held, metadata);
            assert_eq!(state.metadata().charged, metadata);
            assert!(state.transient().peak_charged > 0);
            assert_eq!(model.inspect_stats().live_blocks(), Some(1));
            assert_eq!(m.len(), 6);
            assert_eq!(m.capacity(), cap);
            assert_eq!(dropped.get(), 0);
            assert_eq!(first, ptr::from_ref(m.get(&0).expect("same allocation")));
            for key in 0..6 {
                assert_eq!(m.get(&key).expect("old payload").id, key);
            }
        }
    }
    control.stage.set("finish");
    control.position.set(usize::MAX);
    control.called.set(0);
    m.try_reserve(cap).expect("retry");
    assert_eq!(control.called.get(), m.len());
    control.stage.set("");
    m.try_insert(
        6,
        Owner {
            id: 6,
            dropped: &dropped,
        },
    )
    .expect("new owner");
    let mut owners: Vec<_> = m.values_mut().collect();
    owners.sort_by_key(|v| v.id);
    for (id, v) in owners.iter().enumerate() {
        assert_eq!(v.id, id as u64);
    }
    drop(owners);
    assert_eq!(dropped.get(), 0);
    drop(m);
    assert_eq!(book.snapshot().metadata().charged, 0);
    assert_eq!(book.snapshot().transient().charged, 0);
    assert_eq!(dropped.get(), (1 << 7) - 1);
    assert_eq!(model.inspect_stats().live_blocks(), Some(0));
}

fn batch_unwind<B: Backend<u64>>() {
    let model = model();
    let control = Control::default();
    let mut m = HashMap::<_, _, _, _, B>::with_hasher_in(Builder(&control), &model);
    m.try_insert(1, 41).expect("put");
    let mut s = HashSet::<_, _, _, B>::with_hasher_in(Builder(&control), &model);
    s.try_insert(1).expect("put");
    control.stage.set("build");
    control.position.set(1);
    assert_eq!(m.get_many::<u64, 0>([]), []);
    assert_eq!(m.try_get_disjoint_mut::<u64, 0>([]), Ok([]));
    assert_eq!(s.get_many::<u64, 0>([]), []);
    assert_eq!(s.contains_many::<u64, 0>([]), []);
    assert_eq!(control.called.get(), 0);

    // Even a conflict at index 1 does not skip later user callbacks.
    for position in 1..=3 {
        control.stage.set("write");
        control.position.set(position);
        control.called.set(0);
        let panic = catch_unwind(AssertUnwindSafe(|| {
            let _ = m.try_get_disjoint_mut([&1, &1, &3]);
        }));
        control.stage.set("");
        assert!(panic.is_err());
        assert_eq!(control.called.get(), position);
        assert_eq!(m.get(&1), Some(&41));
        assert_eq!(m.len(), 1);
    }
}

#[test]
fn batch_hash_panic_precedes_any_value_borrow() {
    batch_unwind::<Swiss>();
    #[cfg(feature = "tpht-chained")]
    batch_unwind::<TphtChained>();
}

#[test]
fn hasher_unwind_does_not_transfer_payloads() {
    unwind_at_every_source::<Swiss>();
    #[cfg(feature = "tpht-chained")]
    unwind_at_every_source::<TphtChained>();
}

#[test]
fn rehash_two_zero_sized_arrays_without_losing_logical_owners() {
    let model = model();
    let mut map = HashMap::<_, _, _, _>::with_hasher_in(Build::default(), &model);
    map.try_insert(AlignedZst, AlignedZst).expect("put");
    map.try_reserve(256).expect("grow");
    map.try_shrink_to_fit().expect("shrink");
    assert_eq!(DROPPED.load(Ordering::Relaxed), 0);
    assert_eq!(map.len(), 1);
    drop(map);
    assert_eq!(DROPPED.load(Ordering::Relaxed), 2);
    assert_eq!(model.inspect_stats().live_blocks(), Some(0));
}

fn reservation<B: Backend<u64>>() {
    let model = model();
    let gate = FaultInjectingAllocator::new(&model, None);
    let control = Control::default();
    let mut set = HashSet::<_, _, _, B>::with_hasher_in(Builder(&control), &gate);
    set.try_reserve(0).expect("empty");
    assert_eq!(gate.requests_seen(), 0);
    set.try_reserve(1).expect("reserve");
    assert_eq!(gate.requests_seen(), 1);
    set.try_insert(0).expect("first");
    let count = set.capacity();
    set.try_reserve(count).expect("grow");
    assert_eq!(gate.requests_seen(), 3);
    for i in 1..=count as u64 {
        set.try_insert(i << 32).expect("colliding key");
    }
    set.try_insert(0).expect("duplicate");
    set.try_reserve(0).expect("reserved");
    assert_eq!(set.len(), count + 1);
    assert_eq!(gate.requests_seen(), 3);
    set.clear();
    set.try_shrink_to_fit().expect("empty release");
    assert_eq!(gate.requests_seen(), 3);
    assert_eq!(model.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn reserved_insertions_share_a_home_without_new_requests() {
    reservation::<Swiss>();
    #[cfg(feature = "tpht-chained")]
    reservation::<TphtChained>();
}

fn compare_with_fresh_insertions<B: Backend<u64>>() {
    let model = model();
    let control = Control::default();
    let mut map = HashMap::<_, _, _, _, B>::with_hasher_in(Builder(&control), &model);
    let count = if cfg!(miri) { 12 } else { 240 };
    map.try_reserve(count).expect("initial reserve");
    for i in 0..count as u64 {
        let k = (i << 20) | (i % 5);
        map.try_insert(k, !k).expect("fill");
    }
    for i in (0..count as u64).step_by(5) {
        assert_eq!(map.remove(&(i << 20)), Some(!(i << 20)));
    }
    // Replay the *physical* source walk using ordinary insertions and no
    // migration records. Equality of walks is internal, not an API guarantee.
    let mut fresh = HashMap::<_, _, _, _, B>::with_hasher_in(Builder(&control), &model);
    let additional = map.capacity();
    fresh.try_reserve(map.len() + additional).expect("target");
    for (&k, &v) in &map {
        fresh.try_insert(k, v).expect("reference");
    }
    map.try_reserve(additional).expect("rebuild");
    assert_eq!(map.capacity(), fresh.capacity());
    assert!(map.iter().eq(fresh.iter()));
    let mut positions = Vec::new();
    for (&k, v) in &map {
        assert_eq!(*v, !k);
        assert_eq!(map.get(&k), Some(v));
        positions.push(ptr::from_ref(v).addr());
    }
    positions.sort_unstable();
    positions.dedup();
    assert_eq!(positions.len(), map.len());
}

#[test]
fn placement_agrees_with_replaying_source_slots() {
    compare_with_fresh_insertions::<Swiss>();
    #[cfg(feature = "tpht-chained")]
    compare_with_fresh_insertions::<TphtChained>();
}

#[cfg(not(miri))]
fn events(t: &TracingAllocator<impl Release>) -> Vec<Event> {
    let log = t.try_snapshot().expect("snapshot");
    assert!(!log.overflowed);
    log.events
        .into_iter()
        .map(|event| match event {
            TraceEvent::Allocate {
                request, result, ..
            } => {
                let layout = request.layout();
                if result.is_ok() {
                    Event::Allocate(layout.size(), layout.align())
                } else {
                    Event::Denied(layout.size(), layout.align())
                }
            }
            TraceEvent::Release { request, .. } => {
                Event::Release(request.layout().size(), request.layout().align())
            }
            _ => panic!("unexpected resize or trim"),
        })
        .collect()
}

#[cfg(not(miri))]
#[test]
fn last_physical_slot_sparse_jump_and_shrink() {
    let model = model();
    let trace = TracingAllocator::new(&model, 16).expect("trace");
    let control = Control::default();
    let mut m = HashMap::<_, _, _, _>::with_hasher_in(Builder(&control), &trace);
    m.try_reserve(16).expect("two groups");
    let keys = (0..16u64).map(|i| (i << 16) | 0xffff);
    for key in keys.clone() {
        m.try_insert(key, key).expect("shared home");
    }
    // All 16 keys choose group 4095. Occupying lane 15 stores 0xffff, not a sentinel.
    m.try_reserve(57344 - 16).expect("65,536 slots");
    assert_eq!(m.capacity(), 57344);
    for key in keys.clone() {
        assert_eq!(m.get(&key), Some(&key));
    }
    #[cfg(feature = "diagnostics")]
    assert_eq!(m.probe(&u64::MAX).groups, 2);
    m.try_reserve(57344).expect("131,072 slots");
    for key in keys.clone().skip(4) {
        assert_eq!(m.remove(&key), Some(key));
    }
    m.try_shrink_to_fit().expect("16 slots");
    for key in keys.take(4) {
        assert_eq!(m.get(&key), Some(&key));
    }
    drop(m);
    let log = events(&trace);
    assert_eq!(log[2], Event::Allocate(32, 2));
    assert_eq!(log[4], Event::Release(32, 2));
    assert_eq!(log[6], Event::Allocate(64, 4));
    assert_eq!(log[8], Event::Release(64, 4));
    assert_eq!(log[10], Event::Allocate(8, 2));
    assert_eq!(log[12], Event::Release(8, 2));
    assert_eq!(log.len(), 14);
}

#[cfg(not(miri))]
#[test]
fn growth_obeys_exact_byte_and_block_quota() {
    const PEAK: usize = 3_571_712;
    const MAIN_ALIGN: usize = align_of::<u64>();
    for (budget, blocks) in [
        (PEAK - 1, 3),
        (PEAK, 3),
        (PEAK + 1, 3),
        (3_801_088, 3),
        (usize::MAX, 2),
    ] {
        let model = model();
        let q = Quota::new(&model, QuotaLimits::new(budget, blocks));
        let t = TracingAllocator::new(&q, 8).expect("trace");
        let mut m = HashMap::<u64, u64, _, _>::with_hasher_in(Build::default(), &t);
        m.try_reserve(57_344).expect("old");
        for i in 0..57_344 {
            m.try_insert(i, i).expect("fill");
        }
        let before = ptr::from_ref(m.get(&0).expect("key"));
        let Entry::Vacant(v) = m.try_entry(57_344).expect("lookup") else {
            panic!("absent key")
        };
        assert_eq!(events(&t).len(), 1);
        let success = budget >= PEAK && blocks == 3;
        let result = v.try_insert(57_344);
        if success {
            assert_eq!(*result.expect("budget"), 57_344);
            assert_eq!(m.len(), 57_345);
            assert_eq!(model.inspect_stats().peak_live_bytes(), Some(PEAK));
        } else {
            let err = result.expect_err("scratch denied");
            assert_eq!(
                err.error(),
                ReserveError::Alloc(AllocError::quota_exceeded())
            );
            assert_eq!(err.into_inputs(), (57_344, 57_344));
            assert_eq!(m.len(), 57_344);
            assert_eq!(m.capacity(), 57_344);
            assert_eq!(before, ptr::from_ref(m.get(&0).expect("unchanged")));
            assert_eq!(model.inspect_stats().peak_live_bytes(), Some(3_342_336));
        }
        for i in 0..m.len() as u64 {
            assert_eq!(m.get(&i), Some(&i));
        }
        drop(m);
        let expected = if success {
            vec![
                Event::Allocate(1_114_112, MAIN_ALIGN),
                Event::Allocate(2_228_224, MAIN_ALIGN),
                Event::Allocate(229_376, 4),
                Event::Release(1_114_112, MAIN_ALIGN),
                Event::Release(229_376, 4),
                Event::Release(2_228_224, MAIN_ALIGN),
            ]
        } else {
            vec![
                Event::Allocate(1_114_112, MAIN_ALIGN),
                Event::Allocate(2_228_224, MAIN_ALIGN),
                Event::Denied(229_376, 4),
                Event::Release(2_228_224, MAIN_ALIGN),
                Event::Release(1_114_112, MAIN_ALIGN),
            ]
        };
        assert_eq!(events(&t), expected);
        assert_eq!(q.stats().live_blocks(), 0);
    }
}

#[cfg(all(feature = "tpht-chained", feature = "diagnostics", not(miri)))]
fn chained_width<B: Backend<u64>>(n: usize, slots: usize, width: usize) {
    let model = model();
    let t = TracingAllocator::new(&model, 8).expect("trace");
    let mut set = HashSet::<u64, _, _, B>::with_hasher_in(Build::default(), &t);
    set.try_reserve(n).expect("old");
    assert_eq!(set.capacity(), n);
    for i in 0..=n as u64 {
        set.try_insert(i).expect("insert");
    }
    let info = set.diagnostics();
    assert_eq!(info.slots, slots);
    assert!(info.slots + info.heads > 65_536);
    for i in 0..=n as u64 {
        assert!(set.contains(&i));
    }
    drop(set);
    let log = events(&t);
    assert_eq!(log[2], Event::Allocate(n * width, width));
    assert_eq!(log[4], Event::Release(n * width, width));
    assert_eq!(log.len(), 6);
}

#[cfg(all(feature = "tpht-chained", feature = "diagnostics", not(miri)))]
#[test]
fn chained_indices_encode_slots_not_edges() {
    for (n, slots) in [(42_595, 65_532), (42_719, 65_786)] {
        let width = if slots == 65_532 { 2 } else { 4 };
        chained_width::<ChainedConfig<true, false>>(n, slots, width);
        chained_width::<ChainedConfig<true, true>>(n, slots, width);
    }
    for (n, slots) in [(41_503, 65_532), (41_624, 65_786)] {
        let width = if slots == 65_532 { 2 } else { 4 };
        chained_width::<ChainedConfig<false, false>>(n, slots, width);
        chained_width::<ChainedConfig<false, true>>(n, slots, width);
    }
}
