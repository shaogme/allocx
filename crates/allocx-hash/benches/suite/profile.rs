//! Instrumented allocations only: never link this counter into a timing build.
use crate::{
    adapters::{LocalMap, LocalSet, StdMap, StdSet, Table},
    measurements::{Metric, Series},
    traces::{Case, Generator, Trace},
};
use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    hint::black_box,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
};

struct Meter;

#[global_allocator]
static HEAP: Meter = Meter;
static ACTIVE: AtomicBool = AtomicBool::new(false);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static MAX: AtomicUsize = AtomicUsize::new(0);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static FREES: AtomicUsize = AtomicUsize::new(0);
static REALLOCS: AtomicUsize = AtomicUsize::new(0);
static INVALID: AtomicBool = AtomicBool::new(false);

// SAFETY: The single-threaded harness forwards each request unmodified to System.
// No allocating, locking, or panicking code may be called from an allocator hook.
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // SAFETY: Same layout and preconditions as caller.
        let p = unsafe { System.alloc(l) };
        if !p.is_null() && ACTIVE.load(Relaxed) {
            Self::take(l.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        // SAFETY: Preserve the zeroing contract.
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() && ACTIVE.load(Relaxed) {
            Self::take(l.size());
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // SAFETY: Return to the same System domain with the exact original layout.
        unsafe { System.dealloc(p, l) };
        if ACTIVE.load(Relaxed) {
            Self::give(l.size());
        }
    }

    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        // SAFETY: Preserve pointer ownership on null and native realloc behavior.
        let q = unsafe { System.realloc(p, l, n) };
        if !q.is_null() && ACTIVE.load(Relaxed) {
            REALLOCS.fetch_add(1, Relaxed);
            Self::give(l.size());
            Self::take(n);
        }
        q
    }
}

impl Meter {
    fn take(n: usize) {
        ALLOCS.fetch_add(1, Relaxed);
        MAX.fetch_max(n, Relaxed);
        let live = LIVE.fetch_add(n, Relaxed).wrapping_add(n);
        if live < n {
            INVALID.store(true, Relaxed);
        }
        PEAK.fetch_max(live, Relaxed);
    }

    fn give(n: usize) {
        FREES.fetch_add(1, Relaxed);
        if LIVE.fetch_sub(n, Relaxed) < n {
            INVALID.store(true, Relaxed);
        }
    }

    fn begin() {
        assert!(!ACTIVE.load(Relaxed));
        for x in [&LIVE, &PEAK, &MAX, &ALLOCS, &FREES, &REALLOCS] {
            x.store(0, Relaxed);
        }
        INVALID.store(false, Relaxed);
        ACTIVE.store(true, Relaxed);
    }

    fn end() {
        ACTIVE.store(false, Relaxed);
        assert!(!INVALID.load(Relaxed));
        assert_eq!(LIVE.load(Relaxed), 0);
        assert_eq!(ALLOCS.load(Relaxed), FREES.load(Relaxed));
    }
}

pub(crate) struct Profile;

impl Profile {
    pub(crate) fn run(config: &BenchConfig, output: &mut Output, tr: &Trace, scale: usize) {
        for &case in Generator::cases(scale) {
            audit::<StdMap, LocalMap>(config, output, tr, scale, case);
            audit::<StdSet, LocalSet>(config, output, tr, scale, case);
        }
    }
}

fn audit<A: Table, B: Table>(
    config: &BenchConfig,
    output: &mut Output,
    tr: &Trace,
    scale: usize,
    case: Case,
) {
    let id = format!("core.{}.{case:?}.{scale}", B::KIND);
    for lane in [Stage::Space, Stage::Structure] {
        if lane == Stage::Structure && case != Case::Hit {
            continue;
        }
        let action = if lane == Stage::Structure {
            Case::Churn
        } else {
            case
        };
        let spec = Workload {
            id: &id,
            lane,
            seed: tr.seed,
            items: tr.keys.len() as u64,
            unit: "table",
            setup: if lane == Stage::Structure {
                "fresh and fully rotated; probe all hits and misses"
            } else {
                "core trace; clear then drop; requested bytes, not RSS"
            },
            allocator: "metered System",
            trace_digest: tr.signature,
            expected: Datum {
                units_per_iter: 1,
                digest: A::verify(tr, action),
            },
            comparison: Comparison::Absolute,
        };
        match config.inputs().stage {
            Stage::Plan => output.plan(config, &spec).expect("profile plan"),
            Stage::Verify => {
                let digest = B::verify(tr, action);
                output
                    .check(
                        &spec,
                        Datum {
                            units_per_iter: 1,
                            digest,
                        },
                    )
                    .expect("profile check");
            }
            stage if stage == lane => {
                let mut rows = Series::new(output, &spec, "candidate");
                if lane == Stage::Space {
                    space::<B>(tr, case, &mut rows);
                    let mut rows = Series::new(output, &spec, "reference");
                    space::<A>(tr, case, &mut rows);
                } else {
                    probes::<B>(tr, &mut rows)
                }
            }
            _ => {}
        }
    }
}

fn space<T: Table>(tr: &Trace, case: Case, rows: &mut Series<'_>) {
    let n = tr.keys.len();
    let mut events = Vec::with_capacity(n);
    let mut initial = 0;
    let mut initial_peak = 0;
    Meter::begin();
    let mut t = T::empty(tr.builder);
    if case != Case::Grow {
        t.reserve(n);
    }
    for (i, &k) in tr.keys.iter().enumerate() {
        let before = ALLOCS.load(Relaxed);
        let _ = t.put(k, Generator::value(k));
        if case == Case::Grow && ALLOCS.load(Relaxed) != before {
            assert!(events.len() < events.capacity());
            events.push(i);
        }
    }
    if !matches!(case, Case::Grow | Case::Reserve) {
        initial = LIVE.load(Relaxed);
        initial_peak = PEAK.load(Relaxed);
    }
    match case {
        Case::Churn => {
            for (i, &k) in tr.hits.iter().enumerate() {
                let f = tr.fresh[i];
                black_box(t.erase(k));
                let before = ALLOCS.load(Relaxed);
                black_box(t.put(f, Generator::value(f)));
                if ALLOCS.load(Relaxed) != before {
                    assert!(events.len() < events.capacity());
                    events.push(i);
                }
                black_box(t.get(f));
                black_box(t.get(tr.miss[i]));
            }
        }
        Case::Repeat => {
            black_box(t.edits(tr, case));
        }
        Case::Hit => {
            black_box(t.queries(&tr.hits));
        }
        Case::Miss => {
            black_box(t.queries(&tr.miss));
        }
        Case::Scan => {
            black_box(t.sum());
        }
        Case::Reserve | Case::Grow => {}
    }
    let live = LIVE.load(Relaxed);
    let peak = PEAK.load(Relaxed);
    let capacity = t.capacity();
    let view = t.diagnostics();
    assert_eq!(t.len(), n);
    rows.check(t.sum());
    t.clear();
    let clear_live = LIVE.load(Relaxed);
    drop(t);
    Meter::end();
    let (slots, control) = if let Some(d) = view {
        assert_eq!(live, d.bytes);
        let control = if d.heads == 0 {
            d.slots
        } else {
            d.slots + d.heads + d.slots.div_ceil(8) + d.heads.div_ceil(8)
        };
        (Some(d.slots), Some(control))
    } else {
        (None, None)
    };
    rows.emit(
        "prefill",
        &[
            Metric::new("live", initial, "byte"),
            Metric::new("peak", initial_peak, "byte"),
        ],
    );
    rows.emit(
        "final",
        &[
            Metric::new("live", live, "byte"),
            Metric::new("peak", peak, "byte"),
            Metric::new("capacity", capacity, "item"),
        ],
    );
    rows.record("final", 0, &Metric::optional("physical", slots, "slot"));
    rows.record("final", 0, &Metric::optional("control", control, "byte"));
    rows.emit("clear", &[Metric::new("live", clear_live, "byte")]);
    rows.emit(
        "drop",
        &[
            Metric::new("live", LIVE.load(Relaxed), "byte"),
            Metric::new("max_request", MAX.load(Relaxed), "byte"),
            Metric::new("allocations", ALLOCS.load(Relaxed), "call"),
            Metric::new("releases", FREES.load(Relaxed), "call"),
            Metric::new("reallocations", REALLOCS.load(Relaxed), "call"),
        ],
    );
    for (event, &i) in events.iter().enumerate() {
        rows.record(
            "insertion",
            event,
            &Metric::new("allocation_at", i, "input-index"),
        );
    }
}

fn probes<T: Table>(tr: &Trace, rows: &mut Series<'_>) {
    let mut t = T::build(tr, true);
    let n = tr.keys.len();
    for stage in ["fresh", "rotated"] {
        let hits = if stage == "rotated" {
            black_box(t.edits(tr, Case::Churn));
            &tr.fresh
        } else {
            &tr.hits
        };
        let d = t.diagnostics().expect("structural audit");
        for (op, keys) in [("hit", hits), ("miss", &tr.miss)] {
            let mut groups = Vec::with_capacity(n);
            let mut comparisons = Vec::with_capacity(n);
            let mut scans = 0usize;
            let mut scanned = 0usize;
            for k in keys {
                let p = t.probe(k).expect("public probe API");
                assert_eq!(t.get(*k).is_some(), op == "hit");
                groups.push(p.groups);
                comparisons.push(p.comparisons);
                scans += usize::from(p.spill_scan > 0);
                scanned += p.spill_scan;
            }
            groups.sort_unstable();
            comparisons.sort_unstable();
            let p99 = (n * 99).div_ceil(100) - 1;
            let step = format!("{stage}-{op}");
            let visits = if d.heads == 0 {
                "swiss-group"
            } else {
                "chained-slot"
            };
            rows.emit(
                &step,
                &[
                    Metric::new("slots", d.slots, "slot"),
                    Metric::new("main", d.bytes, "byte"),
                    Metric::new("tombstones", d.deleted, "slot"),
                    Metric::new("heads", d.heads, "slot"),
                    Metric::new("spills", d.spills, "slot"),
                    Metric::new("marked_heads", d.marked_heads, "slot"),
                    Metric::new("longest_chain", d.longest_chain, "slot"),
                    Metric::new("visits", groups.iter().sum(), visits),
                    Metric::new("p99_visits", groups[p99], visits),
                    Metric::new("max_visits", groups[n - 1], visits),
                    Metric::new("comparisons", comparisons.iter().sum(), "comparison"),
                    Metric::new("p99_comparisons", comparisons[p99], "comparison"),
                    Metric::new("max_comparisons", comparisons[n - 1], "comparison"),
                    Metric::new("spill_scans", scans, "scan"),
                    Metric::new("scanned", scanned, "slot"),
                ],
            );
        }
    }
    rows.check(t.sum());
}
