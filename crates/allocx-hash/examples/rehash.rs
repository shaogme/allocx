//! One rebuild per sample. Run with "audit" to count hashes and trace requests,
//! "tiny" to repeat just the 14-key cases, or no arguments to time the full
//! matrix. Both timing modes disable hash counting and allocator tracing.
use std::{
    cell::Cell,
    env,
    fmt::Debug,
    hash::{BuildHasher, Hash, Hasher},
    hint::black_box,
    time::Instant,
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
    sample: usize,
    op: Op,
    calls: Cell<usize>,
}

#[derive(Debug, Eq, PartialEq)]
#[repr(align(128))]
struct Aligned([u8; 256]);

struct Observation {
    old: Diagnostics,
    new: Diagnostics,
    ns: u128,
}

struct Build<'a, const AUDIT: bool>(&'a Case);

struct Mixer {
    state: u64,
    rounds: usize,
}

impl<const AUDIT: bool> BuildHasher for Build<'_, AUDIT> {
    type Hasher = Mixer;

    fn build_hasher(&self) -> Mixer {
        if AUDIT {
            self.0.calls.set(self.0.calls.get() + 1);
        }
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
    fn measure<const AUDIT: bool>(&self, action: impl FnOnce()) -> u128 {
        self.calls.set(0);
        let start = Instant::now();
        action();
        let ns = start.elapsed().as_nanos();
        if AUDIT {
            let inserting = !matches!(self.op, Op::Shrink | Op::Jump);
            assert_eq!(self.calls.get(), self.n + usize::from(inserting));
        }
        ns
    }

    fn map<const AUDIT: bool, B, K, V>(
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
        let mut m = HashMap::<_, _, _, _, B>::with_hasher_in(Build::<AUDIT>(self), alloc);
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
        let ns = self.measure::<AUDIT>(|| match self.op {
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
        Observation { old, new, ns }
    }

    fn set<const AUDIT: bool, B: Backend<u64>>(&self, alloc: &impl Release) -> Observation {
        let mut s = HashSet::<_, _, _, B>::with_hasher_in(Build::<AUDIT>(self), alloc);
        s.try_reserve(self.n).expect("initial reserve");
        for i in 0..self.n as u64 {
            s.try_insert(i).expect("fill");
        }
        assert_eq!(s.capacity(), self.n);
        let old = s.diagnostics();
        let ns = self.measure::<AUDIT>(|| {
            black_box(s.try_insert(self.n as u64).expect("growth"));
        });
        assert_eq!(s.len(), self.n + 1);
        let new = s.diagnostics();
        assert!(new.slots > old.slots);
        for i in 0..=self.n as u64 {
            assert!(s.contains(&i));
        }
        Observation { old, new, ns }
    }

    fn execute<const AUDIT: bool>(&self, alloc: &impl Release) -> Observation {
        let key = |i| i as u64;
        let val = |i| i as u64 + 1;
        match self.name {
            "swiss-set" => self.set::<AUDIT, Swiss>(alloc),
            "chained-set" => self.set::<AUDIT, TphtChained>(alloc),
            "chained-map" => self.map::<AUDIT, TphtChained, _, _>(alloc, key, val),
            "swiss-u32" => self.map::<AUDIT, Swiss, _, _>(alloc, |i| i as u32, |i| i as u32 + 1),
            "swiss-aligned" => {
                self.map::<AUDIT, Swiss, _, _>(alloc, key, |i| Aligned([i as u8; 256]))
            }
            "swiss-wide" => self.map::<AUDIT, Swiss, _, _>(alloc, key, |i| [i as u8; 256]),
            "swiss-cleanup" => {
                self.map::<AUDIT, Swiss, _, _>(alloc, |i| if i == 56 { 2 } else { key(i) * 4 }, val)
            }
            _ => self.map::<AUDIT, Swiss, _, _>(alloc, key, val),
        }
    }

    fn run(&self, audit: bool) {
        let model = ModelAllocator::new(ModelConfig {
            region_bytes: 8 << 20,
            max_alignment: 4096,
            max_metadata_records: 8,
        })
        .expect("model");
        let mut requests = Vec::new();
        let observation = if audit {
            let t = TracingAllocator::new(&model, 8).expect("trace");
            let obs = self.execute::<true>(&t);
            let snapshot = t.try_snapshot().expect("trace");
            assert!(!snapshot.overflowed);
            for event in snapshot.events {
                let (sign, request) = match event {
                    TraceEvent::Allocate {
                        request, result, ..
                    } => {
                        assert!(result.is_ok());
                        ('+', request)
                    }
                    TraceEvent::Release { request, .. } => ('-', request),
                    _ => panic!("unexpected resize or trim"),
                };
                let l = request.layout();
                requests.push(format!("{sign}{}@{}", l.size(), l.align()));
            }
            assert!(matches!(requests.len(), 4 | 6));
            obs
        } else {
            self.execute::<false>(&model)
        };
        let Observation { old, new, ns } = observation;
        let stats = model.inspect_stats();
        assert_eq!(stats.live_blocks(), Some(0));
        let peak = stats.peak_live_bytes().expect("peak");
        let scratch = peak
            .checked_sub(old.bytes + new.bytes)
            .expect("peak includes both");
        assert_eq!(scratch % self.n, 0);
        let hashes = if audit {
            self.n.to_string()
        } else {
            String::new()
        };
        println!(
            "{}-{},{},{},{ns},{},{},{},{},{},{},{peak},{},{},{},{},{},{},{hashes},{}",
            self.name,
            self.n,
            self.seed,
            self.sample,
            old.slots,
            new.slots,
            new.heads,
            old.bytes,
            new.bytes,
            scratch,
            scratch / self.n,
            old.deleted,
            new.deleted,
            new.longest_chain,
            new.spills,
            new.marked_heads,
            requests.join(" ")
        );
    }
}

fn main() {
    let mode = env::args().nth(1);
    let audit = mode.as_deref() == Some("audit");
    let tiny = mode.as_deref() == Some("tiny");
    let count = match mode.as_deref() {
        Some("audit") => 1,
        Some("tiny") => 128,
        None => 3,
        _ => panic!("usage: rehash [audit|tiny]"),
    };
    println!(
        "fixture,seed,sample,ns,old_slots,slots,heads,old,new,scratch,peak,width,deleted_before,deleted_after,longest_chain,spills,marked_heads,old_hashes,requests"
    );
    for sample in 0..count {
        for seed in 1..=3 {
            let run = |name, n, op| {
                Case {
                    name,
                    n,
                    seed,
                    sample,
                    op,
                    calls: Cell::new(0),
                }
                .run(audit)
            };
            run("swiss-map", 14, Op::Grow);
            run("swiss-set", 14, Op::Grow);
            if tiny {
                continue;
            }
            for n in [28_672, 57_344] {
                run("swiss-map", n, Op::Grow);
                run("swiss-set", n, Op::Grow);
            }
            for n in [123, 42_595, 42_719] {
                run("chained-map", n, Op::Grow);
                run("chained-set", n, Op::Grow);
            }
            run("swiss-jump", 8, Op::Jump);
            run("swiss-shrink", 8, Op::Shrink);
            run("swiss-cleanup", 40, Op::Cleanup);
            run("swiss-u32", 28_672, Op::Grow);
            run("swiss-wide", 3_584, Op::Grow);
            run("swiss-aligned", 3_584, Op::Grow);
            run("swiss-expensive", 28_672, Op::Expensive);
        }
    }
}
