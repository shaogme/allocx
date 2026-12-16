//! Deterministic hosted public-API replay: compare the same trace and report
//! admission and rejection separately. The repository measurement protocol
//! is `docs/benchmarks/README.md#hash-measurement`; this example reads no docs.
use std::{
    collections::{HashMap as StdMap, HashSet as StdSet},
    env,
    hash::{BuildHasher, Hasher},
    hint::black_box,
    time::Instant,
};

use allocx_core::{AllocError, Release, ReserveError};
use allocx_hash::{
    Backend, ChainedConfig, Diagnostics, HashMap, HashSet, InsertOutcome, Probe, SetInsertOutcome,
    Swiss,
};
use allocx_quota::{Quota, QuotaLimits};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

#[derive(Clone, Copy)]
struct Build(u64);

struct Hash(u64);

struct Pair {
    dead: u64,
    fresh: u64,
    hit: u64,
    miss: u64,
}

struct Case {
    n: usize,
    live: usize,
    seed: u64,
    hot: bool,
}

struct Trace {
    case: Case,
    ops: Vec<Pair>,
    signature: u64,
}

struct Run {
    mode: &'static str,
    standard: bool,
    set: bool,
    track: &'static str,
    timed: bool,
    batch: bool,
}

enum Table<A: Release, B: Backend<u64>> {
    Map(HashMap<u64, u64, A, Build, B>),
    Set(HashSet<u64, A, Build, B>),
    StdMap(StdMap<u64, u64, Build>),
    StdSet(StdSet<u64, Build>),
}

#[derive(Default)]
struct Audit {
    completed: usize,
    inserted: usize,
    moved: usize,
    rebuilds: usize,
    cleanup: usize,
    miss_groups: usize,
    miss_eq: usize,
    scan_slots: usize,
    scan_count: usize,
    series: Vec<String>,
}

#[derive(Default)]
struct Samples {
    growth: Vec<u64>,
    insert: Vec<u64>,
    delete: Vec<u64>,
    hit: Vec<u64>,
    miss: Vec<u64>,
}

fn mix(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn value(k: u64) -> u64 {
    mix(k ^ 0x324c_3afd_184b_eb31)
}

impl BuildHasher for Build {
    type Hasher = Hash;

    fn build_hasher(&self) -> Hash {
        Hash(self.0)
    }
}

impl Hasher for Hash {
    fn write(&mut self, b: &[u8]) {
        self.write_u64(u64::from_ne_bytes(b.try_into().expect("u64 keys")));
    }

    fn write_u64(&mut self, k: u64) {
        self.0 = mix(k ^ self.0);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

impl Trace {
    fn make(case: Case, count: usize) -> Self {
        let Case { n, live, seed, hot } = case;
        let hash = |k| mix(k ^ mix(seed));
        let active_home = |k| (hash(k) as usize).wrapping_add(n / 32) & (n - 1) < n / 16;
        let mut pool: Vec<_> = (0..live as u64).collect();
        let mut active: Vec<_> = (0..live)
            .filter(|&i| !hot || active_home(pool[i]))
            .collect();
        if active.is_empty() {
            active = (0..live).collect();
        }
        let mut next = live as u64;
        let mut signature = 0;
        let mut ops = Vec::with_capacity(count);
        for i in 0..count as u64 {
            let p = active[mix((i + 5) ^ seed) as usize % active.len()];
            let dead = pool[p];
            while hot && !active_home(next) {
                next += 1;
            }
            let fresh = next;
            next += 1;
            pool[p] = fresh;
            let hit = pool[active[mix(i.wrapping_add(seed ^ 129)) as usize % active.len()]];
            let mut miss = u64::MAX - i * (n as u64 * 4);
            while hot && !active_home(miss) {
                miss = miss.wrapping_sub(1);
            }
            signature = mix(signature ^ hash(dead) ^ hash(fresh) ^ hash(hit) ^ hash(miss));
            ops.push(Pair {
                dead,
                fresh,
                hit,
                miss,
            });
        }
        Self {
            case,
            ops,
            signature,
        }
    }
}

impl<A: Release, B: Backend<u64>> Table<A, B> {
    fn new(run: &Run, builder: Build, allocator: A) -> Self {
        match (run.standard, run.set) {
            (false, false) => Self::Map(HashMap::with_hasher_in(builder, allocator)),
            (false, true) => Self::Set(HashSet::with_hasher_in(builder, allocator)),
            (true, false) => Self::StdMap(StdMap::with_hasher(builder)),
            (true, true) => Self::StdSet(StdSet::with_hasher(builder)),
        }
    }

    fn reserve(&mut self, n: usize) -> Result<(), ReserveError> {
        match self {
            Self::Map(m) => m.try_reserve(n),
            Self::Set(s) => s.try_reserve(n),
            Self::StdMap(m) => {
                m.reserve(n);
                Ok(())
            }
            Self::StdSet(s) => {
                s.reserve(n);
                Ok(())
            }
        }
    }

    fn insert(&mut self, k: u64, v: u64) -> Result<bool, ReserveError> {
        match self {
            Self::Map(m) => m
                .try_insert(k, v)
                .map(|r| r == InsertOutcome::Inserted)
                .map_err(|e| e.error()),
            Self::Set(s) => s
                .try_insert(k)
                .map(|r| r == SetInsertOutcome::Inserted)
                .map_err(|e| e.error()),
            Self::StdMap(m) => Ok(m.insert(k, v).is_none()),
            Self::StdSet(s) => Ok(s.insert(k)),
        }
    }

    fn get(&self, k: u64) -> Option<u64> {
        match self {
            Self::Map(m) => m.get(&k).copied(),
            Self::Set(s) => s.get(&k).copied(),
            Self::StdMap(m) => m.get(&k).copied(),
            Self::StdSet(s) => s.get(&k).copied(),
        }
    }

    fn remove(&mut self, k: u64) -> Option<u64> {
        match self {
            Self::Map(m) => m.remove(&k),
            Self::Set(s) => s.take(&k),
            Self::StdMap(m) => m.remove(&k),
            Self::StdSet(s) => s.take(&k),
        }
    }

    fn diagnostics(&self) -> Diagnostics {
        match self {
            Self::Map(m) => m.diagnostics(),
            Self::Set(s) => s.diagnostics(),
            _ => Diagnostics::default(),
        }
    }

    fn probe(&self, key: u64) -> Probe {
        match self {
            Self::Map(m) => m.probe(&key),
            Self::Set(s) => s.probe(&key),
            _ => Probe::default(),
        }
    }
}

impl Audit {
    fn sample(&mut self, d: Diagnostics) {
        self.series.push(format!(
            "{}:{}:{}:{}:{}",
            self.completed, d.deleted, d.spills, d.marked_heads, d.longest_chain
        ));
    }

    fn record(&mut self, p: Probe) {
        self.miss_groups += p.groups;
        self.miss_eq += p.comparisons;
        self.scan_slots += p.spill_scan;
        self.scan_count += usize::from(p.spill_scan > 0);
    }
}

fn measure<T>(data: &mut Vec<u64>, timed: bool, f: impl FnOnce() -> T) -> T {
    if !timed {
        return f();
    }
    let now = Instant::now();
    let r = black_box(f());
    data.push(now.elapsed().as_nanos() as u64);
    r
}

fn quantiles(data: &mut [u64]) -> String {
    if data.is_empty() {
        return String::new();
    }
    data.sort_unstable();
    [500, 950, 990, 999, 1000]
        .map(|q| data[(data.len() * q).div_ceil(1000) - 1].to_string())
        .join(":")
}

impl Run {
    fn run<B: Backend<u64>>(&self, tr: &Trace) {
        let Case { n, live, seed, hot } = tr.case;
        let growth = self.track.starts_with("growth");
        let bounded = self.track.ends_with("equal");
        let limit = if bounded {
            n * if self.set { 9 } else { 17 } + 16
        } else {
            usize::MAX
        };
        let model = ModelAllocator::new(ModelConfig {
            region_bytes: 16 << 20,
            max_alignment: 4096,
            max_metadata_records: 8,
        })
        .expect("model");
        let quota = Quota::new(&model, QuotaLimits::new(limit, 3));
        let gate = FaultInjectingAllocator::new(&quota, None);
        let mut t = Table::<_, B>::new(self, Build(mix(seed)), &gate);
        let mut out = Audit::default();
        let mut times = Samples::default();
        let expected = |k| if self.set { k } else { value(k) };
        let mut status = "ok";
        let mut batch_ns = String::new();
        let err = ReserveError::Alloc(AllocError::quota_exceeded());
        if !growth && let Err(e) = t.reserve(live) {
            assert!(bounded && e == err);
            status = "reserve_refused";
        }
        if status == "ok" {
            for k in 0..live as u64 {
                let before = gate.requests_seen();
                let v = expected(k);
                match measure(&mut times.growth, self.timed && growth, || t.insert(k, v)) {
                    Ok(inserted) => assert!(inserted),
                    Err(e) => {
                        assert!(bounded && e == err);
                        assert_eq!(t.get(k), None);
                        status = "growth_refused";
                        break;
                    }
                }
                if before != gate.requests_seen() && k != 0 {
                    out.moved += k as usize;
                    out.rebuilds += 1;
                }
                out.inserted += 1;
            }
        }
        if !growth && status == "ok" {
            let mut slots = t.diagnostics().slots;
            if !self.timed && !self.batch {
                out.sample(t.diagnostics());
            }
            for k in 0..512u64.min(live as u64) {
                assert_eq!(t.get(k), Some(expected(k)));
            }
            let batch_start = self.batch.then(Instant::now);
            for p in &tr.ops {
                assert_eq!(
                    measure(&mut times.delete, self.timed, || t.remove(p.dead)),
                    Some(expected(p.dead))
                );
                let before = gate.requests_seen();
                let v = expected(p.fresh);
                match measure(&mut times.insert, self.timed, || t.insert(p.fresh, v)) {
                    Ok(inserted) => assert!(inserted),
                    Err(e) => {
                        assert!(bounded && e == err);
                        assert_eq!(t.get(p.fresh), None);
                        status = "churn_refused";
                        break;
                    }
                }
                if before != gate.requests_seen() {
                    out.moved += live - 1;
                    out.rebuilds += 1;
                    let current = t.diagnostics().slots;
                    out.cleanup += usize::from(slots == current);
                    slots = current;
                }
                assert_eq!(
                    measure(&mut times.hit, self.timed, || t.get(p.hit)),
                    Some(expected(p.hit))
                );
                assert_eq!(measure(&mut times.miss, self.timed, || t.get(p.miss)), None);
                out.completed += 1;
                if !self.timed && !self.batch {
                    out.record(t.probe(p.miss));
                    if out.completed.is_multiple_of(4096) {
                        out.sample(t.diagnostics());
                    }
                }
            }
            if let Some(start) = batch_start {
                batch_ns = format!(",{}", start.elapsed().as_nanos());
            }
        }
        let d = t.diagnostics();
        assert_eq!(quota.stats().live_requested_bytes(), d.bytes);
        let peak = model.inspect_stats().peak_live_bytes().expect("known");
        assert!(peak <= limit);
        let mode = self.mode;
        let kind = if self.set { "set" } else { "map" };
        println!(
            "{mode},{kind},{n},{live},{seed},{hot},{},{},{:016x},{status},{},{},{},{},{},{peak},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}{batch_ns}",
            self.track,
            self.timed,
            tr.signature,
            out.inserted,
            out.completed,
            d.slots,
            d.heads,
            d.bytes,
            gate.requests_seen(),
            out.moved,
            out.rebuilds,
            out.cleanup,
            d.deleted,
            d.spills,
            d.spill_placements,
            d.marked_heads,
            d.longest_chain,
            out.miss_groups,
            out.miss_eq,
            out.scan_count,
            out.scan_slots,
            quantiles(&mut times.growth),
            quantiles(&mut times.delete),
            quantiles(&mut times.insert),
            quantiles(&mut times.hit),
            quantiles(&mut times.miss),
            out.series.join(";")
        );
        drop(t);
        assert_eq!(quota.stats().live_blocks(), 0);
    }
}

fn main() {
    let mut args = env::args().skip(1);
    let pairs = args
        .next()
        .map_or(20_000, |s| s.parse().expect("pair count"));
    let track = match args.next().as_deref() {
        Some("equal") => "equal",
        Some("growth") => "growth",
        Some("growth-equal") => "growth-equal",
        None | Some("reserve") => "reserve",
        _ => panic!("use reserve/equal/growth/growth-equal"),
    };
    let measurement = args.next();
    let timed = measurement.as_deref() == Some("timing");
    let batch = measurement.as_deref() == Some("batch");
    assert!(
        !batch || track == "reserve",
        "batch requires an unbounded rotation track"
    );
    let extra = if batch { ",batch_ns" } else { "" };
    let ns = args.next().unwrap_or_else(|| "16384,65536".to_owned());
    let modes = args
        .next()
        .unwrap_or_else(|| "swiss,c975,c95,c975s,c95s,std".to_owned());
    println!(
        "mode,kind,n,live,seed,hot,track,timed,signature,status,prefill,completed,slots,heads,bytes,peak,requests,moved,rebuilds,cleanup,deleted,spills,spill_placements,marks,longest,miss_groups,miss_eq,miss_scans,scan_slots,growth_ns,delete_ns,insert_ns,hit_ns,miss_ns,series{extra}"
    );
    for n in ns.split(',').map(|v| v.parse::<usize>().expect("N")) {
        assert!(n.is_power_of_two() && (32..=65536).contains(&n));
        for live in [n * 3 / 4, n * 7 / 8, n * 95 / 100] {
            for seed in [1u64, 2, 3] {
                for hot in [false, true] {
                    if hot && track.starts_with("growth") {
                        continue;
                    }
                    let c = Case { n, live, seed, hot };
                    let tr = Trace::make(
                        c,
                        if track.starts_with("growth") {
                            0
                        } else {
                            pairs
                        },
                    );
                    let mut order: Vec<_> = modes.split(',').collect();
                    let rotation = mix(seed) as usize % order.len();
                    order.rotate_left(rotation);
                    for &mode in &order {
                        if mode == "std" && (track.ends_with("equal") || !timed) {
                            continue;
                        }
                        for set in [false, true] {
                            let mut run = Run {
                                mode: "swiss",
                                standard: mode == "std",
                                track,
                                set,
                                timed,
                                batch,
                            };
                            match mode {
                                "swiss" => run.run::<Swiss>(&tr),
                                "std" => {
                                    run.mode = "std";
                                    run.run::<Swiss>(&tr);
                                }
                                "c975" => {
                                    run.mode = "c975";
                                    run.run::<ChainedConfig<true, false>>(&tr);
                                }
                                "c95" => {
                                    run.mode = "c95";
                                    run.run::<ChainedConfig<false, false>>(&tr);
                                }
                                "c975s" => {
                                    run.mode = "c975s";
                                    run.run::<ChainedConfig<true, true>>(&tr);
                                }
                                "c95s" => {
                                    run.mode = "c95s";
                                    run.run::<ChainedConfig<false, true>>(&tr);
                                }
                                _ => panic!("unknown backend"),
                            }
                        }
                    }
                }
            }
        }
    }
}
