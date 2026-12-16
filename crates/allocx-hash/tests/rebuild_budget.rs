use std::{
    cell::Cell,
    hash::{BuildHasherDefault, DefaultHasher, Hasher},
    num::NonZeroUsize,
    ptr::{self, NonNull},
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, BudgetAxis, BudgetCharge, BudgetCut, BudgetError,
    BudgetPort, Rebuild, Release, ReserveError,
};
use allocx_hash::{Backend, Entry, HashMap, HashSet, InsertOutcome, RebuildError, Swiss};
use allocx_quota::{Book, BudgetLimits};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

#[cfg(feature = "tpht-chained")]
use allocx_hash::TphtChained;

#[cfg(not(miri))]
use {allocx_core::Endpoint, allocx_quota::Overlap};

type Builder = BuildHasherDefault<DefaultHasher>;

const DENIED: ReserveError = ReserveError::Alloc(AllocError::quota_exceeded());

#[derive(Default)]
struct Identity(u64);

#[repr(align(128))]
#[derive(Debug, PartialEq, Eq, Hash)]
struct AlignedZst;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Event {
    allocate: bool,
    request: usize,
    transient: usize,
    metadata: usize,
}

// Observe the account at entry to each allocator operation without logging
// allocations, reentrancy, assertions or an unwind from release.
struct Audit<'a> {
    inner: &'a ModelAllocator,
    book: &'a Book<1>,
    events: Cell<[Option<Event>; 6]>,
}

impl Hasher for Identity {
    fn write(&mut self, _: &[u8]) {}

    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

impl Audit<'_> {
    fn record(&self, allocate: bool, request: AllocRequest) {
        let mut events = self.events.get();
        if let Some(entry) = events.iter_mut().find(|e| e.is_none()) {
            let snapshot = self.book.snapshot();
            *entry = Some(Event {
                allocate,
                request: request.layout().size(),
                transient: snapshot.transient().charged,
                metadata: snapshot.metadata().charged,
            });
            self.events.set(events);
        }
    }
}

// SAFETY: Only the accounting snapshot and fixed-size log precede the
// unchanged request to a single model domain.
unsafe impl Allocate for Audit<'_> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.record(true, request);
        self.inner.try_allocate(request)
    }
}

// SAFETY: Recording does not allocate, panic or touch the caller's storage.
unsafe impl Release for Audit<'_> {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        self.record(false, request);
        // SAFETY: Same live request, domain and ownership.
        unsafe { self.inner.release(ptr, request) };
    }
}

fn model() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: if cfg!(miri) { 1 << 16 } else { 4 << 20 },
        max_alignment: 4096,
        max_metadata_records: 12,
    })
    .expect("test region")
}

fn stable<const N: usize>(book: &Book<N>, metadata: usize) {
    let snapshot = book.snapshot();
    assert!(!snapshot.corrupt());
    assert_eq!(snapshot.transient().charged, 0);
    assert_eq!(snapshot.metadata().held, metadata);
    assert_eq!(snapshot.metadata().charged, metadata);
}

#[test]
fn block_guards_execute_inside_the_staging_reservation() {
    let model = model();
    let book = Book::<1>::new(BudgetLimits::unlimited());
    let audit = Audit {
        inner: &model,
        book: &book,
        events: Cell::new([None; 6]),
    };
    let port = book.bind::<Rebuild>().expect("owner");
    let mut map =
        HashMap::<u64, u64, _, _, Swiss, _>::with_budget_in(Builder::default(), &audit, port);
    map.try_insert(1, 2).expect("first");
    map.try_reserve(20).expect("rebuild");
    stable(&book, 32);
    drop(map);
    let event = |allocate, request, transient, metadata| {
        Some(Event {
            allocate,
            request,
            transient,
            metadata,
        })
    };
    assert_eq!(
        audit.events.get(),
        [
            event(true, 272, 0, 16),
            event(true, 544, 546, 50),
            event(true, 2, 546, 50),
            event(false, 272, 546, 50),
            event(false, 2, 546, 34),
            event(false, 544, 0, 32),
        ]
    );
    stable(&book, 0);
}

#[test]
fn control_bytes_exclude_tail_padding_but_transient_includes_it() {
    let model = model();
    let book = Book::<1>::new(
        BudgetLimits::unlimited()
            .with_transient(130)
            .with_metadata(50),
    );
    let mut map = HashMap::<_, _, _, _, Swiss, _>::with_budget_in(
        Builder::default(),
        &model,
        book.bind::<Rebuild>().expect("owner"),
    );
    map.try_insert(AlignedZst, AlignedZst)
        .expect("first allocation");
    stable(&book, 16);
    assert_eq!(book.snapshot().transient().peak_charged, 0);
    map.try_reserve(20)
        .expect("two 128-byte blocks and 2 bytes of scratch");
    assert_eq!(model.inspect_stats().peak_live_bytes(), Some(258));
    assert_eq!(book.snapshot().transient().peak_charged, 130);
    assert_eq!(book.snapshot().metadata().peak_charged, 50);
    stable(&book, 32);
    map.clear();
    stable(&book, 32);
    // A retained empty allocation still overlaps its replacement, without scratch.
    assert_eq!(map.try_reserve(1000), Err(DENIED));
    map.try_shrink_to_fit().expect("remove backing");
    stable(&book, 0);
}

#[test]
fn deleted_group_cleanup_needs_staging_even_without_capacity_growth() {
    let model = model();
    for limit in [1_167, 1_168] {
        let book = Book::<1>::new(BudgetLimits::unlimited().with_transient(limit));
        let gate = FaultInjectingAllocator::new(&model, None);
        let mut map = HashMap::<u64, u64, _, _, Swiss, _>::with_budget_in(
            BuildHasherDefault::<Identity>::default(),
            &gate,
            book.bind::<Rebuild>().expect("owner"),
        );
        map.try_reserve(56).expect("64 slots");
        for i in 0..56 {
            map.try_insert(4 * i, i).expect("same group");
        }
        for i in 0..16 {
            assert_eq!(map.remove(&(4 * i)), Some(i));
        }
        assert_eq!(map.capacity(), 40);
        let before = book.snapshot();
        assert!(matches!(
            map.try_insert(64, 777),
            Ok(InsertOutcome::Replaced { .. })
        ));
        let Entry::Vacant(entry) = map.try_entry(2).expect("lookup") else {
            panic!("missing key")
        };
        assert_eq!(book.snapshot(), before);
        let result = entry.try_insert(3);
        if limit == 1_167 {
            let err = result.expect_err("new request and 40 u16 records");
            assert_eq!(err.error(), DENIED);
            assert_eq!(err.into_inputs(), (2, 3));
            assert_eq!(gate.requests_seen(), 1);
            assert_eq!(map.capacity(), 40);
        } else {
            assert_eq!(*result.expect("exact limit"), 3);
            assert_eq!(gate.requests_seen(), 3);
            assert_eq!(map.capacity(), 56);
            assert_eq!(book.snapshot().metadata().peak_charged, 64 * 2 + 80);
        }
        assert_eq!(map.get(&64), Some(&777));
        stable(&book, 64);
        drop(map);
        stable(&book, 0);
    }
}

fn faults<B: Backend<u64>>() {
    let model = model();
    for fail in [1, 2, 3] {
        let book = Book::<1>::new(BudgetLimits::unlimited());
        let gate = FaultInjectingAllocator::new(&model, NonZeroUsize::new(fail));
        let constructed = HashSet::<u64, _, _, B, _>::try_with_capacity_and_budget_in(
            512,
            Builder::default(),
            &gate,
            book.bind::<Rebuild>().expect("owner"),
        );
        if fail == 1 {
            let parts = constructed.expect_err("first allocation").into_parts();
            assert!(ptr::eq(parts.allocator.0, &gate));
            stable(&book, 0);
            let mut recovered = HashSet::<u64, _, _, B, _>::with_budget_in(
                parts.value,
                parts.allocator.0,
                parts.allocator.1,
            );
            recovered.try_insert(5).expect("reuse handles");
            assert!(book.snapshot().metadata().held > 0);
            drop(recovered);
        } else {
            let mut set = constructed.ok().expect("initial allocation");
            set.try_insert(5).expect("first key");
            let old = book.snapshot().metadata().held;
            let ptr = ptr::from_ref(set.get(&5).expect("key"));
            assert_eq!(
                set.try_shrink_to_fit(),
                Err(ReserveError::Alloc(AllocError::exhausted()))
            );
            assert_eq!(gate.requests_seen(), fail);
            assert_eq!(ptr, ptr::from_ref(set.get(&5).expect("old block")));
            stable(&book, old);
            assert_eq!(model.inspect_stats().live_blocks(), Some(1));
            set.try_shrink_to_fit().expect("retry");
            assert!(book.snapshot().metadata().held < old);
            drop(set);
        }
        stable(&book, 0);
        assert_eq!(model.inspect_stats().live_blocks(), Some(0));
    }
}

#[test]
fn set_constructor_and_shrink_failures_release_only_the_new_storage() {
    faults::<Swiss>();
    #[cfg(feature = "tpht-chained")]
    faults::<TphtChained>();
}

fn recover_prefix<B: Backend<u64>>() {
    let model = model();
    let gate = FaultInjectingAllocator::new(&model, None);
    let book = Book::<2>::new(BudgetLimits::unlimited().with_transient(0));
    let mut input = (0..256u64).map(|i| (i << 32, i));
    let mut map = HashMap::<_, _, _, _, B, _>::with_budget_in(
        BuildHasherDefault::<Identity>::default(),
        &gate,
        book.bind::<Rebuild>().expect("map"),
    );
    let rejected = map.try_extend(&mut input).expect_err("growth is forbidden");
    assert_eq!(rejected.error(), DENIED);
    let n = map.capacity() as u64;
    assert!(n > 0);
    assert_eq!(map.len(), n as usize);
    assert_eq!(rejected.into_value(), (n << 32, n));
    assert_eq!(input.next(), Some(((n + 1) << 32, n + 1)));
    assert_eq!(gate.requests_seen(), 1);
    let control = book.snapshot().metadata().held;
    stable(&book, control);
    assert!(control > 0);
    let copy = map
        .try_clone_with_budget_in(&gate, book.bind::<Rebuild>().expect("clone"))
        .expect("no staging on a fresh table");
    assert_eq!(map, copy);
    stable(&book, 2 * control);
    let mut iter = copy.into_iter();
    assert!(iter.next().is_some());
    stable(&book, 2 * control);
    drop(iter);
    stable(&book, control);
    map.clear();
    stable(&book, control);
    assert_eq!(map.try_reserve(n as usize + 1), Err(DENIED));
    map.try_shrink_to_fit().expect("release");
    stable(&book, 0);
    let mut input = 0..256u64;
    let mut set = HashSet::<_, _, _, B, _>::with_budget_in(
        Builder::default(),
        &gate,
        book.bind::<Rebuild>().expect("set"),
    );
    let rejected = set.try_extend(&mut input).expect_err("growth refused");
    assert_eq!(rejected.error(), DENIED);
    assert_eq!(rejected.into_value(), n);
    assert_eq!(input.next(), Some(n + 1));
    stable(&book, control);
    drop(set);
    stable(&book, 0);
}

#[test]
fn streaming_failure_retains_prefix_binding_and_clone_needs_its_own_charge() {
    recover_prefix::<Swiss>();
    #[cfg(feature = "tpht-chained")]
    recover_prefix::<TphtChained>();
}

fn resume_last<B: Backend<u64>>() {
    const LIMIT: usize = 1024 * 1024;
    let domain = model();
    let book = Book::<2>::new(BudgetLimits::unlimited().with_transient(LIMIT));
    let peer = book.bind::<Rebuild>().expect("peer");
    let mut map = HashMap::<u64, u64, _, _, B, _>::with_budget_in(
        Builder::default(),
        &domain,
        book.bind::<Rebuild>().expect("map"),
    );
    map.try_reserve(1).expect("first block");
    let n = map.capacity() as u64;
    let mut prefix = (0..n).map(|key| (key, key));
    map.try_extend(&mut prefix).expect("fill reserved slots");
    let charged = book.snapshot().metadata().held;
    let held = peer
        .try_hold(BudgetCharge::rebuild(LIMIT, 0))
        .expect("occupy budget");
    let mut input = [(0, n + 1), (n, 42)].into_iter();
    let rejected = map
        .try_extend(&mut input)
        .expect_err("last pair needs growth");
    assert_eq!(rejected.error(), DENIED);
    assert_eq!(map.get(&0), Some(&(n + 1)));
    assert_eq!(map.len(), n as usize);
    assert_eq!(input.next(), None);
    assert_eq!(book.snapshot().metadata().held, charged);
    drop(held);
    let pair = rejected.into_value();
    assert_eq!(pair, (n, 42));
    map.try_extend(&mut [pair].into_iter())
        .expect("resume only the rejected pair");
    assert_eq!(map.get(&n), Some(&42));
    assert_eq!(map.len(), n as usize + 1);
    drop(map);
    stable(&book, 0);
    assert_eq!(domain.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn configured_stream_recovers_a_final_refusal_after_an_equal_key_replacement() {
    resume_last::<Swiss>();
    #[cfg(feature = "tpht-chained")]
    resume_last::<TphtChained>();
}

#[test]
fn detailed_refusal_identifies_the_failing_owner_axis_not_a_global_last_error() {
    let model = model();
    let gate = FaultInjectingAllocator::new(&model, None);
    let book = Book::<2>::new(
        BudgetLimits::unlimited()
            .with_transient(300)
            .with_metadata(50),
    );
    let port = book.bind::<Rebuild>().expect("owner");
    let mut set = HashSet::<u64, _, _, Swiss, _>::try_with_capacity_and_budget_in(
        20,
        Builder::default(),
        &gate,
        port,
    )
    .ok()
    .expect("reserve");
    set.try_insert(0).expect("insert");
    let peer = book.bind::<Rebuild>().expect("other table");
    let occupied = peer
        .try_hold(BudgetCharge::rebuild(155, 0))
        .expect("concurrent ticket");
    let why = set
        .try_shrink_to_fit_detailed()
        .expect_err("shrink needs 144+2");
    assert_eq!(
        why,
        RebuildError::Budget(BudgetError::Limit {
            cut: BudgetCut::Rebuild,
            axis: BudgetAxis::Transient,
            requested: 146,
            available: 145,
        })
    );
    assert_eq!(why.reserve_error(), DENIED);
    assert_eq!(book.snapshot().transient().pending, 155);
    assert_eq!(book.snapshot().metadata().charged, 32);
    drop(occupied);
    let occupied = peer
        .try_hold(BudgetCharge::metadata(1))
        .expect("metadata ticket");
    assert_eq!(
        set.try_shrink_to_fit_detailed(),
        Err(RebuildError::Budget(BudgetError::Limit {
            cut: BudgetCut::Rebuild,
            axis: BudgetAxis::Metadata,
            requested: 18,
            available: 17,
        }))
    );
    assert_eq!(book.snapshot().transient().charged, 0);
    assert_eq!(book.snapshot().metadata().charged, 33);
    assert_eq!(gate.requests_seen(), 1);
    drop(occupied);
    assert_eq!(
        set.try_reserve_detailed(usize::MAX),
        Err(RebuildError::Reserve(ReserveError::CapacityOverflow))
    );
    set.try_shrink_to_fit_detailed()
        .expect("exact metadata allowance");
    stable(&book, 16);
    drop(set);
    stable(&book, 0);
}

#[cfg(not(miri))]
#[test]
fn swiss_scratch_width_and_pre_admission_are_exact_at_the_65536_slot_boundary() {
    const S: usize = 2_457_600;
    const M: usize = 425_984;
    const O: usize = 3_571_712;
    for ((transient, metadata), (overlap, blocks)) in [
        ((S - 1, M), (O, 3)),
        ((S, M - 1), (O, 3)),
        ((S, M), (O - 1, 3)),
        ((S, M), (O, 2)),
        ((S, M), (O, 3)),
        ((S + 1, M + 1), (O + 1, 3)),
    ] {
        let model = model();
        let gate = FaultInjectingAllocator::new(&model, None);
        let book = Book::<2>::new(
            BudgetLimits::unlimited()
                .with_overlap(overlap, blocks)
                .with_transient(transient)
                .with_metadata(metadata),
        );
        let endpoint = Overlap::new(&gate, book.bind::<Endpoint>().expect("endpoint"));
        let mut map = HashMap::<u64, u64, _, _, Swiss, _>::with_budget_in(
            Builder::default(),
            endpoint,
            book.bind::<Rebuild>().expect("owner"),
        );
        map.try_reserve(57_344).expect("old block");
        let reserved = book.snapshot();
        for key in 0..57_344 {
            map.try_insert(key, !key).expect("reserved");
        }
        assert_eq!(book.snapshot(), reserved);
        stable(&book, 65_536);
        let old = ptr::from_ref(map.get(&0).expect("old key"));
        let result = map.try_insert(57_344, !57_344);
        let snapshot = book.snapshot();
        #[cfg(all(feature = "diagnostic-events", feature = "inspect-ext"))]
        {
            use allocx_core::{
                InspectOutput,
                diagnostics::{DiagnosticRequest, Reading::Exact},
            };
            use allocx_hash::diag::{COMPLETED, HELD_PEAK, PLAN_PEAK};
            let defs = [PLAN_PEAK, HELD_PEAK, COMPLETED];
            let mut nodes = [None];
            let mut details = [None; 3];
            let mut out = InspectOutput::with_diagnostics(
                &mut nodes,
                &mut [],
                &mut details,
                DiagnosticRequest::selected(&defs),
            )
            .expect("capture");
            out.capture(&map);
            for (def, n) in [
                (&PLAN_PEAK, O),
                (
                    &HELD_PEAK,
                    model.inspect_stats().peak_live_bytes().expect("model held"),
                ),
                (&COMPLETED, usize::from(result.is_ok())),
            ] {
                assert!(
                    out.diagnostics()
                        .iter()
                        .flatten()
                        .any(|r| r.def == def && r.value == Exact(n)),
                    "{def:?}: expected {n}, got {:?}",
                    out.diagnostics()
                );
            }
        }
        assert_eq!(snapshot.transient().attempted, S);
        assert_eq!(snapshot.metadata().attempted, M);
        if transient < S || metadata < M || overlap < O || blocks < 3 {
            let error = result.expect_err("insufficient bytes or blocks");
            assert_eq!(error.error(), DENIED);
            assert_eq!(error.into_inputs(), (57_344, !57_344));
            assert_eq!(map.len(), 57_344);
            assert_eq!(old, ptr::from_ref(map.get(&0).expect("same old key")));
            if transient < S || metadata < M {
                assert_eq!(gate.requests_seen(), 1);
                assert_eq!(model.inspect_stats().peak_live_bytes(), Some(1_114_112));
                assert_eq!(snapshot.transient().peak_charged, 0);
                assert_eq!(snapshot.metadata().peak_charged, 65_536);
            } else {
                assert_eq!(gate.requests_seen(), 2);
                assert_eq!(model.inspect_stats().peak_live_bytes(), Some(3_342_336));
                assert_eq!(snapshot.overlap().attempted, O);
                assert_eq!(snapshot.overlap().peak_held, 3_342_336);
                assert_eq!(snapshot.blocks().peak_held, 2);
                assert_eq!(snapshot.transient().peak_charged, S);
                assert_eq!(snapshot.metadata().peak_charged, M);
            }
            assert_eq!(snapshot.overlap().charged, 1_114_112);
            assert_eq!(snapshot.blocks().charged, 1);
            stable(&book, 65_536);
        } else {
            assert_eq!(result.expect("at limit"), InsertOutcome::Inserted);
            assert_eq!(map.len(), 57_345);
            assert_eq!(gate.requests_seen(), 3);
            assert_eq!(model.inspect_stats().peak_live_bytes(), Some(O));
            assert_eq!(snapshot.overlap().peak_held, O);
            assert_eq!(snapshot.overlap().held, 2_228_224);
            assert_eq!(snapshot.blocks().peak_held, 3);
            assert_eq!(snapshot.blocks().held, 1);
            assert_eq!(snapshot.transient().peak_charged, S);
            assert_eq!(snapshot.metadata().peak_charged, M);
            stable(&book, 131_072);
        }
        for i in 0..map.len() as u64 {
            assert_eq!(map.get(&i), Some(&!i));
        }
        drop(map);
        stable(&book, 0);
        assert_eq!(book.snapshot().overlap().charged, 0);
        assert_eq!(book.snapshot().blocks().charged, 0);
    }
}

#[cfg(all(not(miri), feature = "tpht-chained"))]
#[test]
fn chained_precharges_new_geometry_not_old_length_or_incoming_edges() {
    let cases = [(63_893, 65_532usize), (63_894, 65_659usize)];
    for (target, slots) in cases {
        let index = if slots <= 65_536 { 63_400 } else { 126_800 };
        let main = if slots <= 65_536 {
            1_140_672
        } else {
            1_142_848
        };
        let control = slots + 16_384 + slots.div_ceil(8) + 2_048;
        let s = main + index;
        let m = 45_935 + control + index;
        let model = model();
        for allowance in [s - 1, s] {
            let gate = FaultInjectingAllocator::new(&model, None);
            let book = Book::<2>::new(
                BudgetLimits::unlimited()
                    .with_overlap(568_160 + s, 3)
                    .with_transient(allowance)
                    .with_metadata(m),
            );
            let endpoint = Overlap::new(&gate, book.bind::<Endpoint>().expect("endpoint"));
            let mut map = HashMap::<u64, u64, _, _, TphtChained, _>::with_budget_in(
                Builder::default(),
                endpoint,
                book.bind::<Rebuild>().expect("owner"),
            );
            map.try_reserve(31_700).expect("old block");
            for key in 0..31_700 {
                map.try_insert(key, key).expect("reserved");
            }
            stable(&book, 45_935);
            let result = map.try_reserve_detailed(target - map.len());
            let snapshot = book.snapshot();
            assert_eq!(snapshot.metadata().attempted, m);
            assert_eq!(snapshot.transient().attempted, s);
            if allowance < s {
                assert_eq!(
                    result,
                    Err(RebuildError::Budget(BudgetError::Limit {
                        cut: BudgetCut::Rebuild,
                        axis: BudgetAxis::Transient,
                        requested: s,
                        available: allowance,
                    }))
                );
                assert_eq!(gate.requests_seen(), 1);
                stable(&book, 45_935);
            } else {
                result.expect("exact allowance");
                assert_eq!(gate.requests_seen(), 3);
                assert_eq!(model.inspect_stats().peak_live_bytes(), Some(568_160 + s));
                assert_eq!(snapshot.overlap().peak_held, 568_160 + s);
                assert_eq!(snapshot.overlap().charged, main);
                assert_eq!(snapshot.transient().peak_charged, s);
                assert_eq!(snapshot.metadata().peak_charged, m);
                stable(&book, control);
            }
            for key in 0..31_700 {
                assert_eq!(map.get(&key), Some(&key));
            }
            drop(map);
            stable(&book, 0);
        }
    }
}

fn close_after_reservation<B: Backend<u64>>() {
    let model = model();
    let gate = FaultInjectingAllocator::new(&model, None);
    let book = Book::<1>::new(BudgetLimits::unlimited());
    let mut set = HashSet::<u64, _, _, B, _>::with_budget_in(
        BuildHasherDefault::<Identity>::default(),
        &gate,
        book.bind::<Rebuild>().expect("set"),
    );
    set.try_reserve_detailed(10).expect("reserve");
    book.stop_admission();
    let snapshot = book.snapshot();
    for i in 0..set.capacity() as u64 {
        set.try_insert(i << 32).expect("guaranteed insert");
    }
    set.try_insert(0).expect("duplicate");
    assert_eq!(book.snapshot(), snapshot);
    assert_eq!(
        set.try_reserve_detailed(1),
        Err(RebuildError::Budget(BudgetError::Closed))
    );
    assert_eq!(gate.requests_seen(), 1);
    set.clear();
    assert!(!book.is_drained());
    set.try_shrink_to_fit_detailed()
        .expect("release still allowed");
    assert!(book.is_drained());
}

#[test]
fn reserved_capacity_survives_admission_stop() {
    close_after_reservation::<Swiss>();
    #[cfg(feature = "tpht-chained")]
    close_after_reservation::<TphtChained>();
}

#[test]
fn first_control_charge_is_required_for_construction_insertion_and_clone() {
    let model = model();
    let gate = FaultInjectingAllocator::new(&model, None);
    let book = Book::<1>::new(BudgetLimits::unlimited().with_metadata(15));
    let parts = HashMap::<u64, u64, _, _, Swiss, _>::try_with_capacity_and_budget_in(
        1,
        Builder::default(),
        &gate,
        book.bind::<Rebuild>().expect("owner"),
    )
    .expect_err("minimum 16 control bytes")
    .into_parts();
    assert_eq!(parts.error, DENIED);
    let (allocator, port) = parts.allocator;
    let mut table =
        HashMap::<u64, u64, _, _, Swiss, _>::with_budget_in(parts.value, allocator, &port);
    let err = table.try_insert(7, 9).expect_err("first insert");
    assert_eq!(err.error(), DENIED);
    assert_eq!(err.into_inputs(), (7, 9));
    assert_eq!(table.capacity(), 0);
    let mut original = HashMap::<u64, u64, _, _>::with_hasher_in(Builder::default(), &model);
    original.try_insert(7, 9).expect("unmetered table");
    assert_eq!(
        original
            .try_clone_with_budget_in(allocator, &port)
            .expect_err("destination control"),
        DENIED
    );
    assert_eq!(original.get(&7), Some(&9));
    assert_eq!(gate.requests_seen(), 0);
    assert_eq!(book.snapshot().metadata().rejected, 3);
    stable(&book, 0);
}

#[cfg(feature = "inspect-ext")]
#[test]
fn detail_same_probe_map_and_set() {
    use allocx_core::{
        Inspect, InspectOutput,
        diagnostics::{Coverage, DiagnosticRequest, Reading::Exact},
    };
    use allocx_hash::{
        LookupSamples,
        diag::{
            BACKEND, ELIGIBLE, HIT_CMP, HIT_GROUPS, HIT_SCAN, MISS_CMP, MISS_GROUPS, MISS_SCAN,
            SAMPLED, STRIDE,
        },
    };
    fn run<B: Backend<u64>>(chained: bool) {
        let m = model();
        let mut map = HashMap::<u64, u64, _, _, B>::with_hasher_in(Builder::default(), &m);
        let mut set = HashSet::<u64, _, _, B>::with_hasher_in(Builder::default(), &m);
        let mut ms = LookupSamples::new(2).expect("map samples");
        let mut ss = LookupSamples::new(2).expect("set samples");
        assert!(LookupSamples::<B>::new(0).is_none());
        for k in 0..8 {
            map.try_insert(k, k).expect("insert");
            set.try_insert(k).expect("insert");
        }
        for k in 0..16 {
            assert_eq!(map.get_observed(&k, &mut ms), map.get(&k));
            assert_eq!(set.get_observed(&k, &mut ss), set.get(&k));
        }
        for sample in [&ms as &dyn Inspect, &ss] {
            let mut nodes = [None];
            let mut details = [None; 40];
            let mut out = InspectOutput::with_diagnostics(
                &mut nodes,
                &mut [],
                &mut details,
                DiagnosticRequest::cheap(),
            )
            .expect("out");
            out.capture(sample);
            let rows = out.diagnostics();
            for (def, value) in [
                (&BACKEND, usize::from(chained)),
                (&ELIGIBLE, 16),
                (&SAMPLED, 8),
                (&STRIDE, 2),
            ] {
                assert!(
                    rows.iter()
                        .flatten()
                        .any(|r| r.def == def && r.value == Exact(value))
                );
            }
            for def in [
                if chained { &HIT_SCAN } else { &HIT_GROUPS },
                if chained { &MISS_SCAN } else { &MISS_GROUPS },
                &HIT_CMP,
                &MISS_CMP,
            ] {
                let mut sum = 0;
                for r in rows.iter().flatten().filter(|r| r.def == def) {
                    assert!(matches!(
                        r.coverage,
                        Coverage::Sample {
                            taken: 8,
                            eligible: Some(16),
                            ..
                        }
                    ));
                    let Exact(v) = r.value else { panic!("sample") };
                    sum += v;
                }
                assert_eq!(sum, 4);
            }
        }
    }
    run::<Swiss>(false);
    #[cfg(feature = "tpht-chained")]
    run::<TphtChained>(true);
}

#[cfg(feature = "inspect-ext")]
#[test]
fn detail_capture_has_no_hash_or_equality_callbacks_and_observed_looks_up_once() {
    use allocx_core::{InspectOutput, diagnostics::DiagnosticRequest};
    use allocx_hash::LookupSamples;
    use std::hash::Hash;
    #[derive(Debug)]
    struct Key<'a>(&'a Cell<usize>, &'a Cell<usize>);
    impl Hash for Key<'_> {
        fn hash<H: Hasher>(&self, h: &mut H) {
            self.0.set(self.0.get() + 1);
            h.write_u64(1)
        }
    }
    impl PartialEq for Key<'_> {
        fn eq(&self, _: &Self) -> bool {
            self.1.set(self.1.get() + 1);
            true
        }
    }
    impl Eq for Key<'_> {}
    let m = model();
    let (h, e) = (Cell::new(0), Cell::new(0));
    let mut map = HashMap::<Key<'_>, u64, _, _>::with_hasher_in(Builder::default(), &m);
    map.try_insert(Key(&h, &e), 1).expect("insert");
    h.set(0);
    e.set(0);
    let mut samples = LookupSamples::new(1).expect("always");
    assert_eq!(map.get_observed(&Key(&h, &e), &mut samples), Some(&1));
    let mut nodes = [None; 2];
    let mut records = [None; 64];
    let mut out = InspectOutput::with_diagnostics(
        &mut nodes,
        &mut [],
        &mut records,
        DiagnosticRequest::cheap(),
    )
    .expect("out");
    out.capture(&map);
    out.capture(&samples);
    assert_eq!((h.get(), e.get()), (1, 1));
}

#[cfg(all(
    feature = "inspect-ext",
    feature = "tpht-chained",
    feature = "diagnostics"
))]
#[test]
fn detail_chained_structure_prepays_once_and_does_not_guess_the_backend_of_empty_tables() {
    use allocx_core::{
        InspectOutput,
        diagnostics::{
            DiagnosticRequest,
            Reading::{Exact, Unavailable},
            Reason,
        },
    };
    use allocx_hash::diag::{BACKEND, DELETED, LONGEST, MARKED};
    let mem = model();
    let mut table = HashMap::<u64, u64, _, _, TphtChained>::with_hasher_in(
        BuildHasherDefault::<Identity>::default(),
        &mem,
    );
    for seeded in [false, true] {
        if seeded {
            for k in 0..9 {
                table.try_insert(k, k + 1).expect("seed");
            }
        }
        let fields = [BACKEND, DELETED, MARKED, LONGEST];
        let expected = table.diagnostics();
        let cost = expected.slots + expected.heads;
        for budget in [cost.saturating_sub(1), cost] {
            let mut nodes = [None];
            let mut rows = [None; 4];
            let mut out = InspectOutput::with_diagnostics(
                &mut nodes,
                &mut [],
                &mut rows,
                DiagnosticRequest::selected(&fields).with_scan_budget(budget),
            )
            .expect("out");
            out.capture(&table);
            let read = |def| {
                out.diagnostics()
                    .iter()
                    .flatten()
                    .find(|r| r.def == def)
                    .expect("row")
                    .value
            };
            assert_eq!(read(&BACKEND), Exact(1));
            assert_eq!(read(&DELETED), Unavailable(Reason::NotApplicable));
            for (def, v) in [
                (&MARKED, expected.marked_heads),
                (&LONGEST, expected.longest_chain),
            ] {
                assert_eq!(
                    read(def),
                    if budget < cost {
                        Unavailable(Reason::ScanDenied)
                    } else {
                        Exact(v)
                    }
                );
            }
            assert_eq!(
                out.diagnostic_report().expect("summary").scan_used,
                if budget < cost { 0 } else { cost }
            );
        }
    }
}
