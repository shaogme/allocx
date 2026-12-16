//! Replay with a fixed reference size, a separate live count, and four
//! admission tracks. Rejection is data, not an instantaneous success.
//! Repository measurement protocol: `docs/benchmarks/README.md#hash-measurement`.
use crate::measurements::{Metric, Series};
use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload};
use std::{
    collections::BTreeSet,
    fmt::Debug,
    hash::{BuildHasher, Hasher},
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
    set: bool,
    track: &'static str,
}

enum Table<A: Release, B: Backend<u64>> {
    Map(HashMap<u64, u64, A, Build, B>),
    Set(HashSet<u64, A, Build, B>),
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
        let mut signature = mix(seed ^ n as u64 ^ (live as u64).rotate_left(17));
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

fn check_returned<T: Debug + Eq>(returned: T, expected: T) {
    assert_eq!(returned, expected, "refused input must be returned");
}

impl<A: Release, B: Backend<u64>> Table<A, B> {
    fn new(run: &Run, builder: Build, allocator: A) -> Self {
        match run.set {
            false => Self::Map(HashMap::with_hasher_in(builder, allocator)),
            true => Self::Set(HashSet::with_hasher_in(builder, allocator)),
        }
    }

    fn reserve(&mut self, n: usize) -> Result<(), ReserveError> {
        match self {
            Self::Map(m) => m.try_reserve(n),
            Self::Set(s) => s.try_reserve(n),
        }
    }

    fn insert(&mut self, k: u64, v: u64) -> Result<bool, ReserveError> {
        match self {
            Self::Map(m) => m
                .try_insert(k, v)
                .map(|r| r == InsertOutcome::Inserted)
                .map_err(|e| {
                    let error = e.error();
                    check_returned(e.into_inputs(), (k, v));
                    error
                }),
            Self::Set(s) => s
                .try_insert(k)
                .map(|r| r == SetInsertOutcome::Inserted)
                .map_err(|e| {
                    let error = e.error();
                    check_returned(e.into_value(), k);
                    error
                }),
        }
    }

    fn get(&self, k: u64) -> Option<u64> {
        match self {
            Self::Map(m) => m.get(&k).copied(),
            Self::Set(s) => s.get(&k).copied(),
        }
    }

    fn remove(&mut self, k: u64) -> Option<u64> {
        match self {
            Self::Map(m) => m.remove(&k),
            Self::Set(s) => s.take(&k),
        }
    }

    fn diagnostics(&self) -> Diagnostics {
        match self {
            Self::Map(m) => m.diagnostics(),
            Self::Set(s) => s.diagnostics(),
        }
    }

    fn probe(&self, key: u64) -> Probe {
        match self {
            Self::Map(m) => m.probe(&key),
            Self::Set(s) => s.probe(&key),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum End {
    Complete,
    Reserve,
    Growth,
    Rotation,
}

impl Run {
    fn audit<B: Backend<u64>>(
        &self,
        tr: &Trace,
        scale: usize,
        config: &BenchConfig,
        output: &mut Output,
    ) {
        let Case { n, live, seed, hot } = tr.case;
        let temperature = if hot { "hot" } else { "uniform" };
        let kind = if self.set { "set" } else { "map" };
        let id = format!(
            "replay.{}.{kind}.{}.{n}.{scale}.{temperature}",
            self.mode, self.track
        );
        let growth = self.track.starts_with("growth");
        let bounded = self.track.ends_with("equal");
        let limit = if bounded {
            n * if self.set { 9 } else { 17 } + 16
        } else {
            usize::MAX
        };
        let setup = format!(
            "reference={n}; prefill={live}; requested rotations={}; record completed prefix even on refusal",
            tr.ops.len()
        );
        let mut spec = Workload {
            id: &id,
            lane: Stage::Metrics,
            seed,
            items: live as u64,
            unit: "trajectory",
            setup: &setup,
            allocator: "Quota over ModelAllocator; max three blocks",
            trace_digest: tr.signature,
            expected: Datum {
                units_per_iter: 1,
                digest: tr.signature,
            },
            comparison: Comparison::Absolute,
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
        let mut a = Audit::default();
        let mut end = End::Complete;
        let expected = |k| if self.set { k } else { value(k) };
        let denied = ReserveError::Alloc(AllocError::quota_exceeded());
        if !growth && let Err(e) = t.reserve(live) {
            assert!(bounded && e == denied);
            end = End::Reserve;
        }
        if end == End::Complete {
            for k in 0..live as u64 {
                let before = gate.requests_seen();
                if let Err(e) = t.insert(k, expected(k)).map(|inserted| assert!(inserted)) {
                    assert!(bounded && e == denied);
                    assert_eq!(t.get(k), None);
                    end = End::Growth;
                    break;
                }
                if before != gate.requests_seen() && k != 0 {
                    a.moved += k as usize;
                    a.rebuilds += 1;
                }
                a.inserted += 1;
            }
        }
        if end == End::Complete && !growth {
            let mut slots = t.diagnostics().slots;
            for p in &tr.ops {
                assert_eq!(t.remove(p.dead), Some(expected(p.dead)));
                let before = gate.requests_seen();
                if let Err(e) = t
                    .insert(p.fresh, expected(p.fresh))
                    .map(|inserted| assert!(inserted))
                {
                    assert!(bounded && e == denied);
                    assert_eq!(t.get(p.fresh), None);
                    end = End::Rotation;
                    break;
                }
                if before != gate.requests_seen() {
                    a.moved += live - 1;
                    a.rebuilds += 1;
                    let current = t.diagnostics().slots;
                    a.cleanup += usize::from(slots == current);
                    slots = current;
                }
                assert_eq!(t.get(p.hit), Some(expected(p.hit)));
                assert_eq!(t.get(p.miss), None);
                let p = t.probe(p.miss);
                a.miss_groups += p.groups;
                a.miss_eq += p.comparisons;
                a.scan_count += usize::from(p.spill_scan > 0);
                a.scan_slots += p.spill_scan;
                a.completed += 1;
            }
        }
        // An insertion can fail after its predecessor was removed. Reconstruct
        // the accepted prefix independently, including that final deletion.
        let mut keys: BTreeSet<_> = (0..a.inserted as u64).collect();
        for p in &tr.ops[..a.completed] {
            assert!(keys.remove(&p.dead));
            assert!(keys.insert(p.fresh));
        }
        if end == End::Rotation {
            assert!(keys.remove(&tr.ops[a.completed].dead));
        }
        let len = match &t {
            Table::Map(m) => m.len(),
            Table::Set(s) => s.len(),
        };
        assert_eq!(len, keys.len());
        let mut digest = tr.signature ^ (end as u64) ^ (a.completed as u64).rotate_left(23);
        let mut observed = digest;
        for k in keys {
            let v = t.get(k).expect("missing live key");
            assert_eq!(v, expected(k));
            digest = mix(digest ^ mix(k) ^ expected(k).rotate_left(17));
            observed = mix(observed ^ mix(k) ^ v.rotate_left(17));
        }
        spec.expected.digest = digest;
        let d = t.diagnostics();
        assert_eq!(quota.stats().live_requested_bytes(), d.bytes);
        let peak = model.inspect_stats().peak_live_bytes().expect("known");
        assert!(peak <= limit);
        drop(t);
        assert_eq!(quota.stats().live_blocks(), 0);
        assert_eq!(model.inspect_stats().live_blocks(), Some(0));
        if config.inputs().stage == Stage::Plan {
            output.plan(config, &spec).expect("replay plan");
            return;
        }
        if config.inputs().stage == Stage::Verify {
            output
                .check(
                    &spec,
                    Datum {
                        units_per_iter: 1,
                        digest: observed,
                    },
                )
                .expect("replay verify");
            return;
        }
        let mut rows = Series::new(output, &spec, "candidate");
        if bounded {
            rows.emit("budget", &[Metric::new("limit", limit, "byte")]);
        }
        rows.emit(
            "prefix",
            &[
                Metric::new("inserted", a.inserted, "item"),
                Metric::new("rotations", a.completed, "rotation"),
                Metric::new("reserve_refused", usize::from(end == End::Reserve), "bool"),
                Metric::new("growth_refused", usize::from(end == End::Growth), "bool"),
                Metric::new(
                    "rotation_refused",
                    usize::from(end == End::Rotation),
                    "bool",
                ),
                Metric::new("remaining", len, "item"),
            ],
        );
        rows.emit(
            "storage",
            &[
                Metric::new("slots", d.slots, "slot"),
                Metric::new("heads", d.heads, "slot"),
                Metric::new("main", d.bytes, "byte"),
                Metric::new("peak", peak, "byte"),
                Metric::new("requests", gate.requests_seen(), "call"),
                Metric::new("moved", a.moved, "item"),
                Metric::new("rebuilds", a.rebuilds, "rebuild"),
                Metric::new("cleanup", a.cleanup, "rebuild"),
                Metric::new("deleted", d.deleted, "slot"),
                Metric::new("spills", d.spills, "slot"),
                Metric::new("spill_placements", d.spill_placements, "slot"),
                Metric::new("marked_heads", d.marked_heads, "slot"),
                Metric::new("longest_chain", d.longest_chain, "slot"),
            ],
        );
        if a.completed > 0 {
            rows.emit(
                "miss",
                &[
                    Metric::new(
                        "visits",
                        a.miss_groups,
                        if self.mode == "swiss" {
                            "swiss-group"
                        } else {
                            "chained-slot"
                        },
                    ),
                    Metric::new("comparisons", a.miss_eq, "comparison"),
                    Metric::new("scans", a.scan_count, "scan"),
                    Metric::new("scanned", a.scan_slots, "slot"),
                ],
            );
        }
        rows.emit("drop", &[Metric::new("live", 0, "block")]);
    }
}

pub(crate) struct Replay;

impl Replay {
    pub(crate) fn run(config: &BenchConfig, output: &mut Output, seed: u64) {
        let rotations = if config.inputs().size == "smoke" {
            256
        } else {
            20_000
        };
        for n in [16_384, 65_536] {
            for scale in [750, 875, 950] {
                let live = n * scale / 1000;
                for track in ["reserve", "equal", "growth", "growth-equal"] {
                    let growth = track.starts_with("growth");
                    for hot in [false, true] {
                        if growth && hot {
                            continue;
                        }
                        let tr = Trace::make(
                            Case { n, live, seed, hot },
                            if growth { 0 } else { rotations },
                        );
                        for set in [false, true] {
                            let make = |mode| Run { mode, track, set };
                            make("swiss").audit::<Swiss>(&tr, scale, config, output);
                            make("c975")
                                .audit::<ChainedConfig<true, false>>(&tr, scale, config, output);
                            make("c95")
                                .audit::<ChainedConfig<false, false>>(&tr, scale, config, output);
                        }
                    }
                }
            }
        }
    }
}
