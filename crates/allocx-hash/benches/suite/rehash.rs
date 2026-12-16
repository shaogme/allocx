//! Observe and check the actual three requests, not a modeled total.
use crate::measurements::{Metric, Series};
use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload};
use std::{
    cell::Cell,
    fmt::Debug,
    hash::{BuildHasher, Hash, Hasher},
    hint::black_box,
};

use allocx_core::Release;
use allocx_hash::{Backend, Diagnostics, HashMap, HashSet, Swiss, TphtChained};
use allocx_testkit::{InspectStatsExt, ModelAllocator, ModelConfig, TraceEvent, TracingAllocator};

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Grow,
    Jump,
    Shrink,
    Cleanup,
    Expensive,
}

struct Case {
    name: &'static str,
    n: usize,
    seed: u64,
    op: Op,
    calls: Cell<usize>,
}

#[derive(Debug, Eq, PartialEq)]
#[repr(align(128))]
struct Aligned([u8; 256]);

struct Observation {
    old: Diagnostics,
    new: Diagnostics,
}

struct Build<'a>(&'a Case);

struct Mixer {
    state: u64,
    rounds: usize,
}

impl BuildHasher for Build<'_> {
    type Hasher = Mixer;

    fn build_hasher(&self) -> Mixer {
        self.0.calls.set(self.0.calls.get() + 1);
        Mixer {
            state: self.0.seed,
            rounds: match self.0.op {
                Op::Cleanup => 0,
                Op::Expensive => 24,
                _ => 1,
            },
        }
    }
}

impl Hasher for Mixer {
    fn write(&mut self, bytes: &[u8]) {
        self.write_u64(u64::from_ne_bytes(bytes.try_into().expect("integer keys")));
    }

    fn write_u32(&mut self, key: u32) {
        self.write_u64(u64::from(key));
    }

    fn write_u64(&mut self, key: u64) {
        let mut x = key ^ self.state;
        for _ in 0..self.rounds {
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            x ^= x >> 31;
        }
        self.state = x;
    }

    fn finish(&self) -> u64 {
        self.state
    }
}

impl Case {
    fn check_hashes(&self, action: impl FnOnce()) {
        self.calls.set(0);
        action();
        let inserting = !matches!(self.op, Op::Shrink | Op::Jump);
        assert_eq!(self.calls.get(), self.n + usize::from(inserting));
    }

    fn map<B, K, V>(
        &self,
        alloc: &impl Release,
        key: impl Fn(usize) -> K,
        val: impl Fn(usize) -> V,
    ) -> Observation
    where
        B: Backend<K>,
        K: Copy + Hash + Eq + Debug,
        V: Eq + Debug,
    {
        let mut m = HashMap::<_, _, _, _, B>::with_hasher_in(Build(self), alloc);
        let start = if self.op == Op::Cleanup { 16 } else { 0 };
        let end = self.n + start;
        let reserve = if self.op == Op::Shrink { 57_345 } else { end };
        m.try_reserve(reserve).expect("initial reserve");
        for i in 0..end {
            m.try_insert(key(i), val(i)).expect("fill");
        }
        for i in 0..start {
            assert_eq!(m.remove(&key(i)), Some(val(i)));
        }
        assert_eq!(m.len(), self.n);
        let inserting = !matches!(self.op, Op::Jump | Op::Shrink);
        if inserting {
            assert_eq!(m.capacity(), self.n);
        }
        let old = m.diagnostics();
        self.check_hashes(|| match self.op {
            Op::Jump => m.try_reserve(57_345 - self.n).expect("large reserve"),
            Op::Shrink => m.try_shrink_to_fit().expect("shrink"),
            _ => {
                black_box(m.try_insert(key(end), val(end)).expect("automatic rebuild"));
            }
        });
        assert_eq!(m.len(), self.n + usize::from(inserting));
        let new = m.diagnostics();
        match self.op {
            Op::Cleanup => {
                assert_eq!(old.slots, new.slots);
                assert_eq!((old.deleted, new.deleted), (16, 0));
            }
            Op::Shrink => assert!(new.slots < old.slots),
            _ => assert!(new.slots > old.slots),
        }
        for i in start..start + m.len() {
            assert_eq!(m.get(&key(i)), Some(&val(i)));
        }
        Observation { old, new }
    }

    fn set<B: Backend<u64>>(&self, alloc: &impl Release) -> Observation {
        let mut s = HashSet::<_, _, _, B>::with_hasher_in(Build(self), alloc);
        s.try_reserve(self.n).expect("initial reserve");
        for i in 0..self.n as u64 {
            s.try_insert(i).expect("fill");
        }
        assert_eq!(s.capacity(), self.n);
        let old = s.diagnostics();
        self.check_hashes(|| {
            black_box(s.try_insert(self.n as u64).expect("growth"));
        });
        assert_eq!(s.len(), self.n + 1);
        let new = s.diagnostics();
        assert!(new.slots > old.slots);
        for i in 0..=self.n as u64 {
            assert!(s.contains(&i));
        }
        Observation { old, new }
    }

    fn execute(&self, alloc: &impl Release) -> Observation {
        let key = |i| i as u64;
        let val = |i| i as u64 + 1;
        match self.name {
            "swiss-set" => self.set::<Swiss>(alloc),
            "chained-set" => self.set::<TphtChained>(alloc),
            "chained-map" => self.map::<TphtChained, _, _>(alloc, key, val),
            "swiss-u32" => self.map::<Swiss, _, _>(alloc, |i| i as u32, |i| i as u32 + 1),
            "swiss-aligned" => self.map::<Swiss, _, _>(alloc, key, |i| Aligned([i as u8; 256])),
            "swiss-wide" => self.map::<Swiss, _, _>(alloc, key, |i| [i as u8; 256]),
            "swiss-cleanup" => {
                self.map::<Swiss, _, _>(alloc, |i| if i == 56 { 2 } else { key(i) * 4 }, val)
            }
            _ => self.map::<Swiss, _, _>(alloc, key, val),
        }
    }

    fn audit(&self, config: &BenchConfig, out: &mut Output) {
        let id = format!("rehash.{}.{}", self.name, self.n);
        let digest = self.seed.rotate_left(19) ^ self.n as u64;
        let spec = Workload {
            id: &id,
            lane: Stage::Metrics,
            seed: self.seed,
            items: self.n as u64,
            unit: "rebuild",
            setup: "one transition; inspect allocation and release layouts; verify all surviving keys",
            allocator: "TracingAllocator on ModelAllocator",
            trace_digest: digest,
            expected: Datum {
                units_per_iter: 1,
                digest,
            },
            comparison: Comparison::Absolute,
        };
        if config.inputs().stage == Stage::Plan {
            out.plan(config, &spec).expect("rehash plan");
            return;
        }
        let model = ModelAllocator::new(ModelConfig {
            region_bytes: 8 << 20,
            max_alignment: 4096,
            max_metadata_records: 8,
        })
        .expect("model");
        let trace = TracingAllocator::new(&model, 8).expect("trace");
        let Observation { old, new } = self.execute(&trace);
        let snapshot = trace.try_snapshot().expect("trace");
        assert!(!snapshot.overflowed);
        let mut requests = Vec::new();
        let mut releases = Vec::new();
        for event in snapshot.events {
            match event {
                TraceEvent::Allocate {
                    request, result, ..
                } => {
                    assert!(result.is_ok());
                    requests.push(*request.layout());
                }
                TraceEvent::Release { request, .. } => releases.push(*request.layout()),
                _ => panic!("unexpected resize or trim"),
            }
        }
        assert_eq!(requests.len(), 3);
        assert_eq!(releases.len(), 3);
        for &layout in &requests {
            let index = releases
                .iter()
                .position(|&l| l == layout)
                .expect("matching release");
            releases.swap_remove(index);
        }
        let stats = model.inspect_stats();
        assert_eq!(stats.live_blocks(), Some(0));
        let peak = stats.peak_live_bytes().expect("peak");
        let scratch = requests[2].size();
        // Only physical destinations, never the chain heads, determine width.
        let width = if new.slots <= 65536 { 2 } else { 4 };
        assert_eq!(
            (requests[0].size(), requests[1].size()),
            (old.bytes, new.bytes)
        );
        assert_eq!((scratch, requests[2].align()), (self.n * width, width));
        assert_eq!(peak, old.bytes + new.bytes + scratch);
        if config.inputs().stage == Stage::Verify {
            let actual = self.seed.rotate_left(19) ^ (scratch / width) as u64;
            out.check(
                &spec,
                Datum {
                    units_per_iter: 1,
                    digest: actual,
                },
            )
            .expect("rehash verification");
            return;
        }
        let mut rows = Series::new(out, &spec, "candidate");
        rows.check(self.seed.rotate_left(19) ^ (scratch / width) as u64);
        rows.emit(
            "before",
            &[
                Metric::new("slots", old.slots, "slot"),
                Metric::new("tombstones", old.deleted, "slot"),
                Metric::new("main", old.bytes, "byte"),
            ],
        );
        rows.emit(
            "rebuild",
            &[
                Metric::new("scratch", scratch, "byte"),
                Metric::new("index_width", width, "byte"),
                Metric::new("peak", peak, "byte"),
                Metric::new("rehashed", self.n, "key"),
            ],
        );
        rows.emit(
            "after",
            &[
                Metric::new("slots", new.slots, "slot"),
                Metric::new("main", new.bytes, "byte"),
                Metric::new("tombstones", new.deleted, "slot"),
                Metric::new("heads", new.heads, "slot"),
                Metric::new("spills", new.spills, "slot"),
                Metric::new("marked_heads", new.marked_heads, "slot"),
                Metric::new("longest_chain", new.longest_chain, "slot"),
            ],
        );
        for (i, layout) in requests.iter().enumerate() {
            rows.record(
                "requests",
                i,
                &Metric::new("allocated", layout.size(), "byte"),
            );
            rows.record(
                "requests",
                i,
                &Metric::new("alignment", layout.align(), "byte"),
            );
        }
        rows.emit("drop", &[Metric::new("live", 0, "block")]);
    }
}

pub(crate) struct Rehash;

impl Rehash {
    pub(crate) fn run(config: &BenchConfig, out: &mut Output, seed: u64) {
        let mut check = |name, n, op| {
            Case {
                name,
                n,
                seed,
                op,
                calls: Cell::new(0),
            }
            .audit(config, out)
        };
        for n in [14, 28_672, 57_344] {
            check("swiss-map", n, Op::Grow);
            check("swiss-set", n, Op::Grow);
        }
        for n in [123, 42_595, 42_719] {
            check("chained-map", n, Op::Grow);
            check("chained-set", n, Op::Grow);
        }
        check("swiss-jump", 8, Op::Jump);
        check("swiss-shrink", 8, Op::Shrink);
        check("swiss-cleanup", 40, Op::Cleanup);
        check("swiss-u32", 28_672, Op::Grow);
        check("swiss-wide", 3_584, Op::Grow);
        check("swiss-aligned", 3_584, Op::Grow);
        check("swiss-expensive", 28_672, Op::Expensive);
    }
}
