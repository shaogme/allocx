use crate::{
    adapters::{LocalMap, LocalSet, StdMap, StdSet, Table},
    traces::{Case, Generator, Trace},
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    hint::black_box,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
};

struct Meter;

pub(crate) struct Profile;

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

impl Profile {
    pub(crate) fn header(structure: bool) {
        if structure {
            println!(
                "kind,n,seed,signature,stage,op,slots,bytes,deleted,heads,spills,marked,longest,groups,p99group,maxgroup,eq,p99eq,maxeq,scans,slots_scanned"
            );
        } else {
            println!(
                "side,id,n,seed,signature,initial,initial_peak,live,peak,maximum,calls,releases,reallocs,capacity,slots,clear_live,post_drop,control,insert_events"
            );
        }
    }

    pub(crate) fn space(tr: &Trace, scale: usize, sizing: bool) {
        for &case in Generator::cases(scale) {
            if sizing && case != Case::Hit {
                continue;
            }
            Self::one::<StdMap>(tr, case, scale);
            Self::one::<LocalMap>(tr, case, scale);
            Self::one::<StdSet>(tr, case, scale);
            Self::one::<LocalSet>(tr, case, scale);
        }
    }

    fn one<T: Table>(tr: &Trace, case: Case, scale: usize) {
        let n = tr.keys.len();
        let mut events = Vec::with_capacity(128);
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
        t.clear();
        let clear_live = LIVE.load(Relaxed);
        drop(t);
        Meter::end();
        let (side, (slots, control)) = if let Some(d) = view {
            assert_eq!(live, d.bytes);
            let control = if d.heads == 0 {
                d.slots
            } else {
                d.slots + d.heads + d.slots.div_ceil(8) + d.heads.div_ceil(8)
            };
            ("allocx", (d.slots.to_string(), control.to_string()))
        } else {
            ("std", (String::new(), String::new()))
        };
        let indices = events
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(":");
        println!(
            "{side},core.{}.{case:?}.{scale},{n},{},{:016x},{initial},{initial_peak},{live},{peak},{},{},{},{},{capacity},{slots},{clear_live},0,{control},{indices}",
            T::KIND,
            tr.seed,
            tr.signature,
            MAX.load(Relaxed),
            ALLOCS.load(Relaxed),
            FREES.load(Relaxed),
            REALLOCS.load(Relaxed)
        );
    }

    pub(crate) fn structure(tr: &Trace) {
        Self::probes::<LocalMap>(tr);
        Self::probes::<LocalSet>(tr);
    }

    fn probes<T: Table>(tr: &Trace) {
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
                let mut scans = 0_u64;
                let mut scanned = 0_u64;
                for k in keys {
                    let p = t.probe(k).expect("public probe API");
                    assert_eq!(t.get(*k).is_some(), op == "hit");
                    groups.push(p.groups as u64);
                    comparisons.push(p.comparisons as u64);
                    scans += u64::from(p.spill_scan > 0);
                    scanned += p.spill_scan as u64;
                }
                groups.sort_unstable();
                comparisons.sort_unstable();
                let p99 = (n * 99).div_ceil(100) - 1;
                println!(
                    "{},{n},{},{:016x},{stage},{op},{},{},{},{},{},{},{},{},{},{},{},{},{},{scans},{scanned}",
                    T::KIND,
                    tr.seed,
                    tr.signature,
                    d.slots,
                    d.bytes,
                    d.deleted,
                    d.heads,
                    d.spills,
                    d.marked_heads,
                    d.longest_chain,
                    groups.iter().sum::<u64>(),
                    groups[p99],
                    groups[n - 1],
                    comparisons.iter().sum::<u64>(),
                    comparisons[p99],
                    comparisons[n - 1]
                );
            }
        }
    }
}
