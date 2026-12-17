use std::{
    borrow::Borrow,
    cell::Cell,
    hash::{BuildHasherDefault, DefaultHasher, Hash, Hasher},
    num::NonZeroUsize,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    sync::atomic::{AtomicUsize, Ordering},
};

use allocx_core::{AllocError, Rebuild, ReserveError, TryFromIterIn};
use allocx_hash::{Backend, Entry, HashMap, HashSet, InsertOutcome, Swiss};
use allocx_quota::{Book, BudgetLimits, Quota, QuotaLimits};
use allocx_stats::Stats;
use allocx_testkit::{
    FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig, TraceEvent,
    TracingAllocator,
};

#[cfg(feature = "tpht-chained")]
use allocx_hash::TphtChained;

type Builder = BuildHasherDefault<DefaultHasher>;

static ZST_DROPS: AtomicUsize = AtomicUsize::new(0);

#[repr(align(128))]
#[derive(Debug)]
struct Z;

#[repr(align(256))]
#[derive(Clone, Debug)]
struct Wide<'a> {
    dropped: &'a Cell<usize>,
    data: [u8; 257],
}

#[derive(Debug)]
struct Key<'a> {
    id: u64,
    name: &'static str,
    panic: &'a Cell<Option<&'static str>>,
}

#[derive(Debug)]
struct PanicDrop<'a>(&'a Cell<bool>);

impl Drop for Z {
    fn drop(&mut self) {
        ZST_DROPS.fetch_add(1, Ordering::Relaxed);
    }
}

impl Drop for Wide<'_> {
    fn drop(&mut self) {
        self.dropped.set(self.dropped.get() + 1);
    }
}

impl Drop for PanicDrop<'_> {
    fn drop(&mut self) {
        assert!(!self.0.replace(false), "drop");
    }
}

impl Hash for Key<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        assert_ne!(self.panic.get(), Some("hash"));
        self.id.hash(state);
    }
}

impl PartialEq for Key<'_> {
    fn eq(&self, other: &Self) -> bool {
        assert_ne!(self.panic.get(), Some("eq"));
        self.id == other.id
    }
}

impl Eq for Key<'_> {}

impl Borrow<u64> for Key<'_> {
    fn borrow(&self) -> &u64 {
        assert_ne!(self.panic.get(), Some("borrow"));
        &self.id
    }
}

impl Clone for Key<'_> {
    fn clone(&self) -> Self {
        assert_ne!(self.panic.get(), Some("clone"));
        Self {
            id: self.id,
            name: self.name,
            panic: self.panic,
        }
    }
}

fn model() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 1 << 19,
        max_alignment: 4096,
        max_metadata_records: 12,
    })
    .expect("model")
}

fn failed_rebuild<B: Backend<u64>>() {
    for fail in [2, 3] {
        let a = model();
        let gate = FaultInjectingAllocator::new(&a, NonZeroUsize::new(fail));
        let mut m = HashMap::<u64, u64, _, _, B>::try_with_capacity_and_hasher_in(
            1,
            Builder::default(),
            &gate,
        )
        .ok()
        .expect("construct");
        let cap = m.capacity();
        for i in 0..cap as u64 {
            m.try_insert(i, i + 1).expect("fill");
        }
        let address = ptr::from_ref(m.get(&0).expect("key"));
        let Entry::Vacant(v) = m.try_entry(u64::MAX).expect("vacancy") else {
            panic!("absent key")
        };
        let error = v.try_insert(42).expect_err("injected");
        assert_eq!(error.error(), ReserveError::Alloc(AllocError::exhausted()));
        assert_eq!(error.into_inputs(), (u64::MAX, 42));
        assert_eq!(m.len(), cap);
        assert_eq!(m.capacity(), cap);
        assert_eq!(address, ptr::from_ref(m.get(&0).expect("same key")));
        assert_eq!(a.inspect_stats().live_blocks(), Some(1));
        for i in 0..cap as u64 {
            assert_eq!(m.get(&i), Some(&(i + 1)));
        }
        assert_eq!(
            m.try_reserve(usize::MAX),
            Err(ReserveError::CapacityOverflow)
        );
        assert_eq!(gate.requests_seen(), fail);
        m.try_insert(u64::MAX, 42).expect("retry");
        drop(m);
        assert_eq!(a.inspect_stats().live_blocks(), Some(0));
    }
}

fn failed_shrink<B: Backend<u64>>() {
    for fail in [2, 3] {
        let a = model();
        let gate = FaultInjectingAllocator::new(&a, NonZeroUsize::new(fail));
        let mut m = HashSet::<u64, _, _, B>::try_with_capacity_and_hasher_in(
            512,
            Builder::default(),
            &gate,
        )
        .ok()
        .expect("construct");
        m.try_insert(1).expect("put");
        let cap = m.capacity();
        let old = ptr::from_ref(m.get(&1).expect("key"));
        assert_eq!(
            m.try_shrink_to_fit(),
            Err(ReserveError::Alloc(AllocError::exhausted()))
        );
        assert_eq!(m.capacity(), cap);
        assert_eq!(old, ptr::from_ref(m.get(&1).expect("same key")));
        assert_eq!(a.inspect_stats().live_blocks(), Some(1));
        m.try_shrink_to_fit().expect("retry");
        assert!(m.capacity() < cap);
        let other = FaultInjectingAllocator::new(&a, NonZeroUsize::new(1));
        assert_eq!(
            m.try_clone_in(&other).expect_err("copy failure"),
            ReserveError::Alloc(AllocError::exhausted())
        );
        assert!(m.contains(&1));
        drop(m);
        assert_eq!(a.inspect_stats().live_blocks(), Some(0));
    }
}

#[test]
fn swiss_rebuild_failures() {
    failed_rebuild::<Swiss>();
    failed_shrink::<Swiss>();
}

#[cfg(feature = "tpht-chained")]
#[test]
fn chained_rebuild_failures() {
    failed_rebuild::<TphtChained>();
    failed_shrink::<TphtChained>();
}

#[test]
fn construction_and_iteration_failures_return_every_owner() {
    let a = model();
    let gate = FaultInjectingAllocator::new(&a, NonZeroUsize::new(1));
    let e =
        HashMap::<u64, u64, _, _>::try_with_capacity_and_hasher_in(1, Builder::default(), &gate)
            .expect_err("injected");
    assert!(ptr::eq(e.into_parts().allocator, &gate));
    let e = HashSet::<u32, _, _>::try_with_capacity_and_hasher_in(
        usize::MAX,
        Builder::default(),
        &gate,
    )
    .expect_err("overflow");
    assert_eq!(e.error(), ReserveError::CapacityOverflow);
    assert_eq!(gate.requests_seen(), 1);
    for fail in [1, 2, 3] {
        let gate = FaultInjectingAllocator::new(&a, NonZeroUsize::new(fail));
        let e =
            HashMap::<u64, u64, _, Builder>::try_from_iter_in((0..40).map(|n| (n, n + 4)), &gate)
                .expect_err("growing");
        let mut parts = e.into_parts();
        let i = if fail == 1 { 0 } else { 14 };
        assert_eq!(parts.failed, (i, i + 4));
        assert_eq!(parts.partial.len(), i as usize);
        assert_eq!(parts.remaining.next(), Some((i + 1, i + 5)));
        drop(parts);
        let gate = FaultInjectingAllocator::new(&a, NonZeroUsize::new(fail));
        let e = HashSet::<u64, _, Builder>::try_from_iter_in(0..40, &gate).expect_err("growing");
        let mut parts = e.into_parts();
        assert_eq!(parts.failed, i);
        assert_eq!(parts.remaining.next(), Some(i + 1));
        assert_eq!(parts.partial.len(), i as usize);
    }
    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn charged_peak_and_exact_release() {
    let a = model();
    let trace = TracingAllocator::new(&a, 12).expect("trace");
    let budget = Quota::new(&trace, QuotaLimits::new(usize::MAX, 2));
    let stats = Stats::new(&budget);
    let mut m = HashMap::<u64, u64, _, _>::with_hasher_in(Builder::default(), &stats);
    m.try_insert(1, 1).expect("first");
    assert_eq!(
        m.try_reserve(14),
        Err(ReserveError::Alloc(AllocError::quota_exceeded()))
    );
    assert_eq!(m.get(&1), Some(&1));
    assert_eq!(stats.inspect_stats().live_blocks(), Some(1));
    drop(m);
    assert_eq!(budget.stats().live_blocks(), 0);
    let events = trace.try_snapshot().expect("snapshot").events;
    let mut outstanding = Vec::new();
    for event in events {
        match event {
            TraceEvent::Allocate {
                request,
                result: Ok(()),
                ..
            } => outstanding.push(request),
            TraceEvent::Release { request, .. } => {
                let ix = outstanding
                    .iter()
                    .position(|r| *r == request)
                    .expect("matching request");
                outstanding.swap_remove(ix);
            }
            _ => panic!("unexpected allocator operation"),
        }
    }
    assert!(outstanding.is_empty());
    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn user_callbacks_never_see_partially_moved_storage() {
    let a = model();
    let quiet = Cell::new(None);
    let switches: Vec<_> = (0..8).map(|_| Cell::new(None)).collect();
    let book = Book::<2>::new(BudgetLimits::unlimited());
    let mut m = HashMap::<Key<'_>, u64, _, _, Swiss, _>::with_budget_in(
        Builder::default(),
        &a,
        book.bind::<Rebuild>().expect("owner"),
    );
    for (i, switch) in switches.iter().enumerate() {
        m.try_insert(
            Key {
                id: i as u64,
                name: "original",
                panic: switch,
            },
            i as u64,
        )
        .expect("insert");
    }
    let duplicate = Key {
        id: 1,
        name: "unused",
        panic: &quiet,
    };
    let InsertOutcome::Replaced {
        unused_key,
        old_value,
    } = m.try_insert(duplicate, 10).expect("replace")
    else {
        panic!("duplicate")
    };
    assert_eq!(old_value, 1);
    assert_eq!(unused_key.name, "unused");
    assert_eq!(m.get_key_value(&1u64).expect("stored").0.name, "original");
    let old = m.capacity();
    for (i, switch) in switches.iter().enumerate() {
        for trigger in ["eq", "hash", "borrow", "clone", "predicate"] {
            switch.set(Some(trigger));
            let r = catch_unwind(AssertUnwindSafe(|| match trigger {
                "hash" => {
                    m.try_reserve(64).expect("resource");
                }
                "clone" => {
                    drop(
                        m.try_clone_with_budget_in(&a, book.bind::<Rebuild>().expect("clone port"))
                            .expect("resource"),
                    );
                }
                "eq" => {
                    let _ = m.try_insert(
                        Key {
                            id: i as u64,
                            name: "incoming",
                            panic: &quiet,
                        },
                        55,
                    );
                }
                "borrow" => {
                    let _ = m.remove(&(i as u64));
                }
                _ => m.retain(|k, _| {
                    assert_ne!(k.id, i as u64);
                    true
                }),
            }));
            switch.set(None);
            assert!(r.is_err(), "{trigger} not invoked");
            let state = book.snapshot();
            assert!(!state.corrupt());
            assert_eq!(state.metadata().held, 16);
            assert_eq!(state.metadata().charged, 16);
            assert_eq!(state.transient().charged, 0);
            assert_eq!(m.len(), 8);
            assert_eq!(m.capacity(), old);
            assert_eq!(a.inspect_stats().live_blocks(), Some(1));
            for j in 0..8_u64 {
                assert_eq!(m.get(&j).copied(), Some(if j == 1 { 10 } else { j }));
            }
        }
    }
}

#[test]
fn clone_hash_panic_drops_pending_and_published_values() {
    let source = model();
    let destination = model();
    let switches: Vec<_> = (0..24).map(|_| Cell::new(None)).collect();
    let dropped = Cell::new(0);
    let mut table = HashMap::<Key<'_>, _, _, _>::with_hasher_in(Builder::default(), &source);
    for (i, switch) in switches.iter().enumerate() {
        let key = Key {
            id: i as u64,
            name: "original",
            panic: switch,
        };
        let value = Wide {
            dropped: &dropped,
            data: [i as u8; 257],
        };
        table.try_insert(key, value).expect("insert");
    }
    let last = table.iter().last().expect("populated").0;
    last.panic.set(Some("hash"));
    assert!(catch_unwind(AssertUnwindSafe(|| table.try_clone_in(&destination))).is_err());
    last.panic.set(None);
    assert_eq!(destination.inspect_stats().live_blocks(), Some(0));
    assert_eq!(dropped.get(), table.len());
    let copy = table.try_clone_in(&destination).expect("retry");
    for (k, v) in &table {
        assert_eq!(copy.get(k).expect("cloned value").data, v.data);
    }
    drop((table, copy));
    assert_eq!(dropped.get(), 3 * switches.len());
}

#[test]
fn panic_in_clear_detaches_the_block_before_dropping() {
    let a = model();
    let panic = Cell::new(true);
    let book = Book::<1>::new(BudgetLimits::unlimited().with_metadata(16));
    let mut m = HashMap::<u64, _, _, _, Swiss, _>::with_budget_in(
        Builder::default(),
        &a,
        book.bind::<Rebuild>().expect("owner"),
    );
    for i in 0..5 {
        m.try_insert(i, PanicDrop(&panic)).expect("insert");
    }
    assert_eq!(book.snapshot().metadata().held, 16);
    assert!(catch_unwind(AssertUnwindSafe(|| m.clear())).is_err());
    assert_eq!(book.snapshot().metadata().charged, 0);
    assert!(m.is_empty());
    assert_eq!(m.capacity(), 0);
    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
    m.try_insert(8, PanicDrop(&panic))
        .expect("reuse after unwind");
    assert_eq!(book.snapshot().metadata().held, 16);
    panic.set(true);
    assert!(catch_unwind(AssertUnwindSafe(|| drop(m.into_iter()))).is_err());
    assert_eq!(book.snapshot().metadata().charged, 0);
    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
}

fn aligned<B: Backend<u64>>() {
    let a = model();
    let dropped = Cell::new(0);
    let mut m = HashMap::<u64, _, _, _, B>::with_hasher_in(Builder::default(), &a);
    for i in 0..22 {
        m.try_insert(
            i,
            Wide {
                dropped: &dropped,
                data: [i as u8; 257],
            },
        )
        .expect("put");
    }
    m.try_reserve(200).expect("move");
    m.try_shrink_to_fit().expect("shrink");
    for (k, v) in &mut m {
        assert_eq!(v.data[256], *k as u8);
        assert_eq!(ptr::from_ref(v).addr() % 256, 0);
    }
    let mut owned = m.into_iter();
    drop(owned.next());
    drop(owned);
    assert_eq!(dropped.get(), 22);
    let mut z = HashMap::<u64, Z, _, _, B>::with_hasher_in(Builder::default(), &a);
    let start = ZST_DROPS.load(Ordering::Relaxed);
    for i in 0..22 {
        z.try_insert(i, Z).expect("zst");
    }
    let values: Vec<_> = z.values_mut().collect();
    assert_eq!(values.len(), 22);
    drop(values);
    z.retain(|k, _| k % 2 == 0);
    drop(z);
    assert_eq!(ZST_DROPS.load(Ordering::Relaxed) - start, 22);
    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn aligned_zst_and_payload_lifetimes() {
    aligned::<Swiss>();
    #[cfg(feature = "tpht-chained")]
    aligned::<TphtChained>();
}

#[test]
fn streaming_panic_keeps_the_prefix_and_does_not_poll_for_another_item() {
    let a = model();
    let switch = Cell::new(None);
    let key = |id, name| Key {
        id,
        name,
        panic: &switch,
    };
    for stage in ["hash", "eq"] {
        let mut map = HashMap::<_, _, _, Builder>::with_hasher_in(Builder::default(), &a);
        let mut input = [
            (key(7, "first"), 1),
            (key(7, "second"), 2),
            (key(8, "tail"), 3),
        ]
        .into_iter()
        .inspect(|(k, _)| {
            if k.name == "second" {
                switch.set(Some(stage))
            }
        });
        assert!(catch_unwind(AssertUnwindSafe(|| map.try_extend(&mut input))).is_err());
        switch.set(None);
        assert_eq!(map.get(&7), Some(&1));
        assert_eq!(input.next().expect("tail").0.name, "tail");
    }

    let panic = Cell::new(true);
    let mut map = HashMap::<u64, _, _, Builder>::with_hasher_in(Builder::default(), &a);
    let mut input = [
        (1, PanicDrop(&panic)),
        (1, PanicDrop(&panic)),
        (2, PanicDrop(&panic)),
    ]
    .into_iter();
    assert!(catch_unwind(AssertUnwindSafe(|| map.try_extend(&mut input))).is_err());
    assert!(map.contains_key(&1));
    assert_eq!(input.next().expect("tail").0, 2);
    drop(map);
    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn insertion_only_build_preserves_first_key_across_growth_and_duplicate_panics() {
    let a = model();
    let switch = Cell::new(None);
    let key = |id, name| Key {
        id,
        name,
        panic: &switch,
    };
    let stream = || {
        (0..35)
            .map(|id| key(id, "first"))
            .chain((0..35).rev().map(|id| key(id, "last")))
    };
    let map = HashMap::<_, _, _, Builder>::try_from_iter_in(
        stream().enumerate().map(|(i, k)| (k, i)),
        &a,
    )
    .ok()
    .expect("map");
    let set = HashSet::<_, _, Builder>::try_from_iter_in(stream(), &a)
        .ok()
        .expect("set");
    assert_eq!((map.len(), set.len()), (35, 35));
    for i in 0..35u64 {
        let (stored, value) = map.get_key_value(&i).expect("stored map key");
        assert_eq!(stored.name, "first");
        assert_eq!(*value, 69 - i as usize);
        assert_eq!(set.get(&i).expect("stored set key").name, "first");
    }
    drop((map, set));
    for stage in ["hash", "eq"] {
        let mut polled = 0;
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                let input = stream().inspect(|k| {
                    polled += 1;
                    if k.name == "last" {
                        switch.set(Some(stage));
                    }
                });
                let _ = HashSet::<_, _, Builder>::try_from_iter_in(input, &a);
            }))
            .is_err()
        );
        switch.set(None);
        assert_eq!(polled, 36);
        assert_eq!(a.inspect_stats().live_blocks(), Some(0));
    }
    let panic = Cell::new(true);
    let input = [(1, PanicDrop(&panic)), (1, PanicDrop(&panic))];
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _ = HashMap::<u64, _, _, Builder>::try_from_iter_in(input, &a);
        }))
        .is_err()
    );
    assert!(!panic.get());
    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
}
