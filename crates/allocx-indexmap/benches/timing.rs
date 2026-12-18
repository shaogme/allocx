use std::{
    hash::{BuildHasher, Hasher},
    hint::black_box,
    io::{Error, Result},
    time::{Duration, Instant},
};

use allocx_bench::{BenchConfig, Comparison, Datum, HostSystem, Output, Stage, Workload};
use allocx_indexmap::{IndexMap, IndexSet};
use indexmap::{IndexMap as UpMap, IndexSet as UpSet};

#[derive(Clone, Copy)]
pub(crate) struct Seed(u64);

pub struct Mixer(u64);

impl Seed {
    pub(crate) const fn new(value: u64) -> Self {
        Self(value)
    }
}

impl Mixer {
    fn combine(self, value: u64) -> u64 {
        let mut x = (self.0 ^ value).wrapping_mul(0xa076_1d64_78bd_642f);
        x ^= x >> 31;
        x = x.wrapping_mul(0xe703_7ed1_a0b4_28db);
        x ^ (x >> 33)
    }
}

impl Hasher for Mixer {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = Self(self.0).combine(value);
    }
}

impl BuildHasher for Seed {
    type Hasher = Mixer;

    fn build_hasher(&self) -> Mixer {
        Mixer(self.0)
    }
}

#[derive(Clone, Copy)]
enum Job {
    Hit,
    Miss,
    Rank,
    Scan,
    Reverse,
    AppendReserved,
    AppendGrow,
    Overwrite,
    Swap,
    ShiftFront,
    ShiftMiddle,
    ShiftLast,
    Churn,
    Refill,
}

#[derive(Clone, Copy)]
enum Kind {
    Narrow,
    Wide,
    Set,
}

struct Case {
    id: &'static str,
    job: Job,
    kind: Kind,
    limit: Option<usize>,
}

const CASES: [Case; 26] = [
    Case::map("map.hit", Job::Hit),
    Case::map("map.miss", Job::Miss),
    Case::map("map.rank", Job::Rank),
    Case::map("map.scan", Job::Scan),
    Case::map("map.scan.reverse", Job::Reverse),
    Case::map("map.append.reserved", Job::AppendReserved),
    Case::map("map.append.grow", Job::AppendGrow),
    Case::map("map.overwrite", Job::Overwrite),
    Case::map("map.swap.middle", Job::Swap),
    Case::map("map.shift.front", Job::ShiftFront),
    Case::map("map.shift.middle", Job::ShiftMiddle),
    Case::map("map.shift.last", Job::ShiftLast),
    Case::map("map.churn", Job::Churn),
    Case::map("map.clear-refill", Job::Refill),
    Case::wide("map.wide.shift.front", Job::ShiftFront),
    Case::wide("map.wide.churn", Job::Churn),
    Case::set("set.hit", Job::Hit),
    Case::set("set.scan", Job::Scan),
    Case::set("set.swap.churn", Job::Churn),
    Case::set("set.shift.middle", Job::ShiftMiddle),
    Case::tiny("map.boundary.1", 1),
    Case::tiny("map.boundary.8", 8),
    Case::tiny("map.boundary.14", 14),
    Case::tiny("map.boundary.15", 15),
    Case::tiny("map.boundary.28", 28),
    Case::tiny("map.boundary.29", 29),
];

impl Case {
    const fn map(id: &'static str, job: Job) -> Self {
        Self {
            id,
            job,
            kind: Kind::Narrow,
            limit: None,
        }
    }

    const fn wide(id: &'static str, job: Job) -> Self {
        Self {
            id,
            job,
            kind: Kind::Wide,
            limit: None,
        }
    }

    const fn set(id: &'static str, job: Job) -> Self {
        Self {
            id,
            job,
            kind: Kind::Set,
            limit: None,
        }
    }

    const fn tiny(id: &'static str, items: usize) -> Self {
        Self {
            id,
            job: Job::AppendGrow,
            kind: Kind::Narrow,
            limit: Some(items),
        }
    }
}

fn digest(seed: u64, key: u64, value: u64) -> u64 {
    seed.rotate_left(7)
        .wrapping_add(key ^ value.rotate_left(21))
        ^ 0x9e37_79b9_7f4a_7c15
}

trait Table<const W: usize>: Sized {
    fn empty(seed: u64, reserve: usize) -> Self;

    fn insert(&mut self, key: u64, value: u64);

    fn get(&self, key: u64) -> Option<u64>;

    fn at(&self, rank: usize) -> Option<(u64, u64)>;

    fn remove<const SHIFT: bool>(&mut self, rank: usize) -> (u64, u64);

    fn clear(&mut self);

    fn scan<const REVERSE: bool>(&self) -> u64;
}

struct Direct<const W: usize>(IndexMap<u64, [u64; W], HostSystem, Seed>);

struct Reference<const W: usize>(UpMap<u64, [u64; W], Seed>);

struct DirectSet(IndexSet<u64, HostSystem, Seed>);

struct ReferenceSet(UpSet<u64, Seed>);

// Independent dense vector oracle, intentionally not a hash table.
struct Linear(Vec<(u64, u64)>);

impl<const W: usize> Table<W> for Direct<W> {
    fn empty(seed: u64, reserve: usize) -> Self {
        Self(
            IndexMap::try_with_capacity_and_hasher_in(reserve, Seed::new(seed), HostSystem)
                .expect("host storage"),
        )
    }

    fn insert(&mut self, key: u64, value: u64) {
        self.0.try_insert(key, [value; W]).expect("host storage");
    }

    fn get(&self, key: u64) -> Option<u64> {
        self.0.get(&key).map(|v| v[0])
    }

    fn at(&self, rank: usize) -> Option<(u64, u64)> {
        self.0.get_at(rank).map(|(&k, v)| (k, v[0]))
    }

    fn remove<const SHIFT: bool>(&mut self, rank: usize) -> (u64, u64) {
        let (k, v) = if SHIFT {
            self.0.shift_remove_at(rank)
        } else {
            self.0.swap_remove_at(rank)
        }
        .expect("live rank");
        (k, v[0])
    }

    fn clear(&mut self) {
        self.0.clear();
    }

    fn scan<const REVERSE: bool>(&self) -> u64 {
        let it = self.0.iter();
        if REVERSE {
            it.rev().fold(0, |d, (&k, v)| digest(d, k, v[0]))
        } else {
            it.fold(0, |d, (&k, v)| digest(d, k, v[0]))
        }
    }
}

impl<const W: usize> Table<W> for Reference<W> {
    fn empty(seed: u64, reserve: usize) -> Self {
        Self(UpMap::with_capacity_and_hasher(reserve, Seed::new(seed)))
    }

    fn insert(&mut self, key: u64, value: u64) {
        self.0.insert(key, [value; W]);
    }

    fn get(&self, key: u64) -> Option<u64> {
        self.0.get(&key).map(|v| v[0])
    }

    fn at(&self, rank: usize) -> Option<(u64, u64)> {
        self.0.get_index(rank).map(|(&k, v)| (k, v[0]))
    }

    fn remove<const SHIFT: bool>(&mut self, rank: usize) -> (u64, u64) {
        let (k, v) = if SHIFT {
            self.0.shift_remove_index(rank)
        } else {
            self.0.swap_remove_index(rank)
        }
        .expect("live rank");
        (k, v[0])
    }

    fn clear(&mut self) {
        self.0.clear();
    }

    fn scan<const REVERSE: bool>(&self) -> u64 {
        let it = self.0.iter();
        if REVERSE {
            it.rev().fold(0, |d, (&k, v)| digest(d, k, v[0]))
        } else {
            it.fold(0, |d, (&k, v)| digest(d, k, v[0]))
        }
    }
}

impl Table<0> for DirectSet {
    fn empty(seed: u64, reserve: usize) -> Self {
        Self(
            IndexSet::try_with_capacity_and_hasher_in(reserve, Seed::new(seed), HostSystem)
                .expect("host storage"),
        )
    }

    fn insert(&mut self, key: u64, _: u64) {
        self.0.try_insert(key).expect("host storage");
    }

    fn get(&self, key: u64) -> Option<u64> {
        self.0.get(&key).copied()
    }

    fn at(&self, rank: usize) -> Option<(u64, u64)> {
        self.0.get_at(rank).map(|&key| (key, key))
    }

    fn remove<const SHIFT: bool>(&mut self, rank: usize) -> (u64, u64) {
        let key = if SHIFT {
            self.0.shift_remove_at(rank)
        } else {
            self.0.swap_remove_at(rank)
        }
        .expect("live rank");
        (key, key)
    }

    fn clear(&mut self) {
        self.0.clear();
    }

    fn scan<const REVERSE: bool>(&self) -> u64 {
        let it = self.0.iter();
        if REVERSE {
            it.rev().fold(0, |d, &k| digest(d, k, k))
        } else {
            it.fold(0, |d, &k| digest(d, k, k))
        }
    }
}

impl Table<0> for ReferenceSet {
    fn empty(seed: u64, reserve: usize) -> Self {
        Self(UpSet::with_capacity_and_hasher(reserve, Seed::new(seed)))
    }

    fn insert(&mut self, key: u64, _: u64) {
        self.0.insert(key);
    }

    fn get(&self, key: u64) -> Option<u64> {
        self.0.get(&key).copied()
    }

    fn at(&self, rank: usize) -> Option<(u64, u64)> {
        self.0.get_index(rank).map(|&key| (key, key))
    }

    fn remove<const SHIFT: bool>(&mut self, rank: usize) -> (u64, u64) {
        let key = if SHIFT {
            self.0.shift_remove_index(rank)
        } else {
            self.0.swap_remove_index(rank)
        }
        .expect("live rank");
        (key, key)
    }

    fn clear(&mut self) {
        self.0.clear();
    }

    fn scan<const REVERSE: bool>(&self) -> u64 {
        let it = self.0.iter();
        if REVERSE {
            it.rev().fold(0, |d, &k| digest(d, k, k))
        } else {
            it.fold(0, |d, &k| digest(d, k, k))
        }
    }
}

impl<const W: usize> Table<W> for Linear {
    fn empty(_: u64, reserve: usize) -> Self {
        Self(Vec::with_capacity(reserve))
    }

    fn insert(&mut self, key: u64, value: u64) {
        let v = if W == 0 { key } else { value };
        if let Some((_, old)) = self.0.iter_mut().find(|(k, _)| *k == key) {
            *old = v;
        } else {
            self.0.push((key, v));
        }
    }

    fn get(&self, key: u64) -> Option<u64> {
        self.0.iter().find(|(k, _)| *k == key).map(|&(_, v)| v)
    }

    fn at(&self, rank: usize) -> Option<(u64, u64)> {
        self.0.get(rank).copied()
    }

    fn remove<const SHIFT: bool>(&mut self, rank: usize) -> (u64, u64) {
        if SHIFT {
            self.0.remove(rank)
        } else {
            self.0.swap_remove(rank)
        }
    }

    fn clear(&mut self) {
        self.0.clear();
    }

    fn scan<const REVERSE: bool>(&self) -> u64 {
        let it = self.0.iter();
        if REVERSE {
            it.rev().fold(0, |d, &(k, v)| digest(d, k, v))
        } else {
            it.fold(0, |d, &(k, v)| digest(d, k, v))
        }
    }
}

struct Trace<'a> {
    case: &'a Case,
    order: Vec<u64>,
    seed: u64,
}

impl<'a> Trace<'a> {
    fn new(case: &'a Case, n: usize, seed: u64) -> Self {
        let mut order: Vec<_> = (0..case.limit.unwrap_or(n) as u64).collect();
        let mut x = seed;
        for i in (1..order.len()).rev() {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
            order.swap(i, (x >> 32) as usize % (i + 1));
        }
        Self { case, order, seed }
    }

    fn read_only(&self) -> bool {
        matches!(
            self.case.job,
            Job::Hit | Job::Miss | Job::Rank | Job::Scan | Job::Reverse
        )
    }

    fn value(&self, key: u64) -> u64 {
        key.rotate_left(21) ^ self.seed
    }

    fn prepare<const W: usize, T: Table<W>>(&self) -> T {
        if matches!(self.case.job, Job::AppendGrow) {
            return T::empty(self.seed, 0);
        }
        let mut table = T::empty(self.seed, self.order.len());
        if !matches!(self.case.job, Job::AppendReserved) {
            for &key in &self.order {
                table.insert(key, self.value(key));
            }
        }
        table
    }

    fn query<const W: usize, T: Table<W>>(&self, table: &T) -> u64 {
        match self.case.job {
            Job::Hit | Job::Miss => {
                let offset = if matches!(self.case.job, Job::Miss) {
                    self.order.len() as u64
                } else {
                    0
                };
                self.order.iter().fold(0, |d, &k| {
                    let query = black_box(k ^ offset.wrapping_shl(16));
                    digest(d, query, table.get(query).unwrap_or(u64::MAX))
                })
            }
            Job::Rank => self.order.iter().fold(0, |d, &k| {
                let (key, value) = table.at(black_box(k) as usize).expect("within order");
                digest(d, key, value)
            }),
            Job::Scan => table.scan::<false>(),
            Job::Reverse => table.scan::<true>(),
            _ => panic!("unexpected read-only job"),
        }
    }

    fn updates<const W: usize, T: Table<W>>(&self, table: &mut T) -> u64 {
        let n = self.order.len();
        match self.case.job {
            Job::AppendReserved | Job::AppendGrow | Job::Refill | Job::Overwrite => {
                if matches!(self.case.job, Job::Refill) {
                    table.clear();
                }
                let changed = u64::from(matches!(self.case.job, Job::Overwrite));
                for &key in &self.order {
                    let k = black_box(key);
                    table.insert(k, self.value(k).wrapping_add(changed));
                }
                0
            }
            Job::Swap | Job::ShiftFront | Job::ShiftMiddle | Job::ShiftLast => {
                let count = self.edit_count();
                (0..count).fold(0, |d, i| {
                    let remaining = n - i;
                    let (k, v) = match self.case.job {
                        Job::Swap => table.remove::<false>(remaining / 2),
                        Job::ShiftFront => table.remove::<true>(0),
                        Job::ShiftMiddle => table.remove::<true>(remaining / 2),
                        Job::ShiftLast => table.remove::<true>(remaining - 1),
                        _ => panic!("unexpected removal"),
                    };
                    digest(d, k, v)
                })
            }
            Job::Churn => (0..self.edit_count()).fold(0, |d, i| {
                let (old, v) = table.remove::<false>(self.order[i] as usize);
                let k = black_box(n as u64 + i as u64);
                table.insert(k, self.value(k));
                digest(d, old, v)
            }),
            _ => panic!("unexpected mutation job"),
        }
    }

    fn edit_count(&self) -> usize {
        let n = self.order.len();
        match self.case.job {
            // A short tail trajectory would need to rebuild a full fixture
            // thousands of times to calibrate one 10ms span. Amortize setup
            // over half a table without timing it.
            Job::Swap | Job::ShiftLast | Job::Churn => (n / 2).max(1),
            // Front/middle have a linear cost per edit. Bound the number of
            // movements while leaving a large suffix live.
            _ => (n / 2).clamp(1, 128),
        }
    }

    fn units(&self) -> u64 {
        match self.case.job {
            Job::Churn | Job::Swap | Job::ShiftFront | Job::ShiftMiddle | Job::ShiftLast => {
                self.edit_count() as u64
            }
            _ => self.order.len() as u64,
        }
    }

    fn measure<const W: usize, T: Table<W>>(&self, repeat: usize) -> (Datum, Duration) {
        let mut result = 0;
        let elapsed = if self.read_only() {
            let table = self.prepare::<W, T>();
            let start = Instant::now();
            for _ in 0..repeat {
                result = black_box(self.query::<W, T>(black_box(&table)));
            }
            start.elapsed()
        } else {
            let mut elapsed = Duration::ZERO;
            for _ in 0..repeat {
                let mut table = self.prepare::<W, T>();
                let start = Instant::now();
                let edits = self.updates::<W, T>(black_box(&mut table));
                elapsed += start.elapsed();
                result = black_box(edits ^ table.scan::<false>());
            }
            elapsed
        };
        (
            Datum {
                units_per_iter: self.units(),
                digest: result,
            },
            elapsed,
        )
    }

    fn lane<const W: usize, A: Table<W>, B: Table<W>>(
        &self,
        config: &BenchConfig,
        out: &mut Output,
    ) -> Result<()> {
        let (expected, _) = self.measure::<W, Linear>(1);
        let workload = Workload {
            id: self.case.id,
            lane: Stage::Timing,
            seed: self.seed,
            items: self.order.len() as u64,
            unit: if matches!(self.case.job, Job::Churn) {
                "remove+insert"
            } else {
                "operation"
            },
            setup: "identical shuffled ranks, seed and payload; table preparation and mutating final digest outside timing",
            allocator: "global System upstream; explicit HostSystem candidate (default replace-copy; not identical realloc)",
            trace_digest: self.order.iter().fold(self.seed, |d, &k| digest(d, k, k)),
            expected,
            comparison: Comparison::Paired("indexmap-2.15.0"),
        };
        match config.inputs().stage {
            Stage::Plan => out.plan(config, &workload),
            Stage::Verify => {
                let (reference, _) = self.measure::<W, A>(1);
                if reference.digest != expected.digest {
                    return Err(Error::other(
                        "reference differs from independent ordered vector",
                    ));
                }
                out.check(&workload, self.measure::<W, B>(1).0)
            }
            Stage::Timing => out.execute_timed(
                config,
                &workload,
                |n| Ok(self.measure::<W, A>(n)),
                |n| Ok(self.measure::<W, B>(n)),
            ),
            _ => Err(Error::other("not a timing phase")),
        }
    }
}

pub struct Timing;

impl Timing {
    pub fn run(config: &BenchConfig, out: &mut Output) -> Result<()> {
        let inputs = config.inputs();
        let n = match (inputs.size.as_str(), inputs.items) {
            ("smoke", None) => 64,
            ("small", None) => 4096,
            ("custom", Some(n @ 16..=16384)) => n,
            _ => return Err(Error::other("use smoke, small or 16..16384 items")),
        };
        for &seed in &inputs.seeds {
            for case in &CASES {
                let trace = Trace::new(case, n, seed);
                match case.kind {
                    Kind::Narrow => trace.lane::<1, Reference<1>, Direct<1>>(config, out)?,
                    Kind::Wide => trace.lane::<32, Reference<32>, Direct<32>>(config, out)?,
                    Kind::Set => trace.lane::<0, ReferenceSet, DirectSet>(config, out)?,
                }
            }
        }
        Ok(())
    }
}
