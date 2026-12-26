use std::{
    hint::black_box,
    io::{Error, Result},
    time::{Duration, Instant},
};

use allocx_bench::{BenchConfig, Comparison, Datum, HostSystem, Output, Stage, Workload};
use allocx_slotmap::{SlotKey, SlotMap, SlotPairMut};
use slotmap::{DefaultKey, SlotMap as Upstream};

type Check = Result<(Datum, Duration)>;

trait Table: Sized {
    type Key: Copy;

    fn with_capacity(count: usize) -> Result<Self>;

    fn insert(&mut self, input: u64) -> Result<Self::Key>;

    fn get(&self, key: Self::Key) -> Option<u64>;

    fn remove(&mut self, key: Self::Key) -> Option<u64>;

    fn clear(&mut self);

    fn sum(&self) -> u64;

    fn count_cursor(&self) -> usize;

    fn len_cursor(&self) -> usize;

    fn pair(&mut self, first: Self::Key, second: Self::Key) -> Option<u64>;
}

struct Direct(SlotMap<u64, HostSystem>);

struct Basic(Upstream<DefaultKey, u64>);

#[derive(Clone, Copy)]
enum Scan {
    Full,
    Half,
    Tenth,
    Percent,
    Cluster,
    Low,
    High,
    Middle,
    Ends,
}

#[derive(Clone, Copy)]
enum Case {
    ReserveInsert,
    GrowthInsert,
    Hit,
    Stale,
    ChurnHot,
    ChurnUniform,
    ClearRefill,
    Count,
    CursorLen,
    ClearEmpty(bool),
    Pair,
    Scan(Scan),
}

struct Trace {
    case: Case,
    values: Vec<u64>,
    order: Vec<usize>,
}

pub struct Timing;

const CASES: [Case; 21] = [
    Case::ReserveInsert,
    Case::GrowthInsert,
    Case::Hit,
    Case::Stale,
    Case::ChurnHot,
    Case::ChurnUniform,
    Case::ClearRefill,
    Case::Scan(Scan::Full),
    Case::Scan(Scan::Half),
    Case::Scan(Scan::Tenth),
    Case::Scan(Scan::Percent),
    Case::Scan(Scan::Cluster),
    Case::Scan(Scan::Low),
    Case::Scan(Scan::High),
    Case::Scan(Scan::Middle),
    Case::Scan(Scan::Ends),
    Case::Count,
    Case::CursorLen,
    Case::ClearEmpty(false),
    Case::ClearEmpty(true),
    Case::Pair,
];

fn fold(sum: u64, item: u64) -> u64 {
    sum.wrapping_add(item.rotate_left(19))
}

impl Table for Direct {
    type Key = SlotKey;

    fn with_capacity(count: usize) -> Result<Self> {
        SlotMap::try_with_capacity_in(count, HostSystem)
            .map(Self)
            .map_err(Error::other)
    }

    #[inline]
    fn insert(&mut self, input: u64) -> Result<SlotKey> {
        self.0
            .try_insert(input)
            .map_err(|error| Error::other(error.error()))
    }

    #[inline]
    fn get(&self, key: SlotKey) -> Option<u64> {
        self.0.get(key).copied()
    }

    #[inline]
    fn remove(&mut self, key: SlotKey) -> Option<u64> {
        self.0.remove(key)
    }

    fn clear(&mut self) {
        self.0.clear();
    }

    fn count_cursor(&self) -> usize {
        self.0.iter().count()
    }

    fn len_cursor(&self) -> usize {
        self.0.iter().len()
    }

    fn pair(&mut self, first: Self::Key, second: Self::Key) -> Option<u64> {
        match self.0.get_pair_mut(first, second).ok()? {
            SlotPairMut::One(a) => Some(*a),
            SlotPairMut::Two(a, b) => Some((*a).wrapping_add(*b)),
        }
    }

    fn sum(&self) -> u64 {
        self.0.iter().fold(0, |sum, (_, &item)| fold(sum, item))
    }
}

impl Table for Basic {
    type Key = DefaultKey;

    fn with_capacity(count: usize) -> Result<Self> {
        Ok(Self(Upstream::with_capacity(count)))
    }

    #[inline]
    fn insert(&mut self, input: u64) -> Result<DefaultKey> {
        Ok(self.0.insert(input))
    }

    #[inline]
    fn get(&self, key: DefaultKey) -> Option<u64> {
        self.0.get(key).copied()
    }

    #[inline]
    fn remove(&mut self, key: DefaultKey) -> Option<u64> {
        self.0.remove(key)
    }

    fn clear(&mut self) {
        self.0.clear();
    }

    fn count_cursor(&self) -> usize {
        self.0.iter().count()
    }

    fn len_cursor(&self) -> usize {
        self.0.iter().len()
    }

    fn pair(&mut self, first: Self::Key, second: Self::Key) -> Option<u64> {
        if first == second {
            return self.get(first);
        }
        let [a, b] = self.0.get_disjoint_mut([first, second])?;
        Some((*a).wrapping_add(*b))
    }

    fn sum(&self) -> u64 {
        self.0.iter().fold(0, |sum, (_, &item)| fold(sum, item))
    }
}

impl Case {
    fn id(self) -> &'static str {
        match self {
            Self::Count => "slotmap.count-cursor",
            Self::CursorLen => "slotmap.cursor-len",
            Self::ClearEmpty(false) => "slotmap.clear-empty",
            Self::ClearEmpty(true) => "slotmap.clear-history",
            Self::Pair => "slotmap.pair",
            Self::Scan(Scan::Low) => "slotmap.scan-low",
            Self::Scan(Scan::High) => "slotmap.scan-high",
            Self::Scan(Scan::Middle) => "slotmap.scan-middle",
            Self::Scan(Scan::Ends) => "slotmap.scan-ends",
            Self::ReserveInsert => "slotmap.reserve-insert",
            Self::GrowthInsert => "slotmap.growth-insert",
            Self::Hit => "slotmap.hit",
            Self::Stale => "slotmap.stale",
            Self::ChurnHot => "slotmap.churn-hot",
            Self::ChurnUniform => "slotmap.churn-uniform",
            Self::ClearRefill => "slotmap.clear-refill",
            Self::Scan(Scan::Full) => "slotmap.scan-full",
            Self::Scan(Scan::Half) => "slotmap.scan-half",
            Self::Scan(Scan::Tenth) => "slotmap.scan-tenth",
            Self::Scan(Scan::Percent) => "slotmap.scan-percent",
            Self::Scan(Scan::Cluster) => "slotmap.scan-cluster",
        }
    }

    fn setup(self) -> &'static str {
        match self {
            Self::CursorLen => "read exact remaining length without advancing or consuming",
            Self::Count => "full history, count the iterator only; no value reads",
            Self::ClearEmpty(false) => "repeated clear of never-issued empty map",
            Self::ClearEmpty(true) => "repeated clear of empty map with retained slot history",
            Self::Pair => {
                "pre-filled table; read two live mutable slots with distinct keys when n > 1"
            }
            Self::Scan(Scan::Low | Scan::High | Scan::Middle | Scan::Ends) => {
                "live entries limited to the selected physical positions"
            }
            Self::ReserveInsert => "new empty pre-reserved table; exclude teardown",
            Self::GrowthInsert => {
                "include empty construction and allocation/copy growth; exclude teardown"
            }
            Self::Hit => "pre-filled table, shuffled live keys",
            Self::Stale => "all old keys removed and replaced before lookup, same live count",
            Self::ChurnHot => "pre-filled table, repeatedly replace same slot",
            Self::ChurnUniform => "pre-filled table, replace each slot once in shuffled order",
            Self::ClearRefill => "pre-filled table, clear then insert same payloads",
            Self::Scan(Scan::Full) => "pre-filled table, all slots kept",
            Self::Scan(Scan::Half | Scan::Tenth | Scan::Percent) => {
                "pre-filled table, holes scattered at fixed spacing"
            }
            Self::Scan(Scan::Cluster) => "pre-filled table, one live cluster near the end",
        }
    }

    fn unit(self) -> &'static str {
        match self {
            Self::ReserveInsert | Self::GrowthInsert => "insert",
            Self::Count => "count-call",
            Self::CursorLen => "len-call",
            Self::ClearEmpty(_) => "clear-call",
            Self::Pair => "pair-call",
            Self::Hit | Self::Stale => "lookup",
            Self::ChurnHot | Self::ChurnUniform => "remove+insert",
            Self::ClearRefill => "entry-cleared-and-refilled",
            Self::Scan(_) => "live-entry-visited",
        }
    }
}

impl Scan {
    fn keep(self, i: usize, total: usize) -> bool {
        match self {
            Self::Low => i == 0,
            Self::High => i + 1 == total,
            Self::Middle => i == total / 2,
            Self::Ends => i == 0 || i + 1 == total,
            Self::Full => true,
            Self::Half => i.is_multiple_of(2),
            Self::Tenth => i.is_multiple_of(10),
            Self::Percent => i.is_multiple_of(100),
            Self::Cluster => i >= total - total.div_ceil(10),
        }
    }
}

impl Trace {
    fn new(case: Case, seed: u64, items: usize) -> Self {
        let values = (0..items)
            .map(|i| (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ seed)
            .collect();
        let mut order: Vec<_> = (0..items).collect();
        let mut state = seed | 1;
        for i in (1..items).rev() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            order.swap(i, (state as usize) % (i + 1));
        }
        Self {
            case,
            values,
            order,
        }
    }

    fn expected(&self) -> Datum {
        let items = self.values.len();
        let sum = self.values.iter().copied().fold(0, fold);
        match self.case {
            Case::Count | Case::CursorLen => Datum {
                units_per_iter: 1,
                digest: items as u64,
            },
            Case::ClearEmpty(_) => Datum {
                units_per_iter: 1,
                digest: 0,
            },
            Case::Pair => Datum {
                units_per_iter: items as u64,
                digest: self.order.iter().enumerate().fold(0, |sum, (j, &idx)| {
                    let a = self.values[idx];
                    let b = self.values[self.order[(j + 1) % items]];
                    fold(sum, if items == 1 { a } else { a.wrapping_add(b) })
                }),
            },
            Case::Stale => Datum {
                units_per_iter: items as u64,
                digest: 0,
            },
            Case::Scan(scan) => {
                let mut units = 0;
                let mut digest = 0;
                for (i, &value) in self.values.iter().enumerate() {
                    if scan.keep(i, items) {
                        units += 1;
                        digest = fold(digest, value);
                    }
                }
                Datum {
                    units_per_iter: units,
                    digest,
                }
            }
            Case::ChurnHot => Datum {
                units_per_iter: items as u64,
                digest: self.values[0].rotate_left(19).wrapping_mul(items as u64),
            },
            _ => Datum {
                units_per_iter: items as u64,
                digest: sum,
            },
        }
    }

    fn trace_digest(&self) -> u64 {
        self.order.iter().fold(self.values.len() as u64, |acc, &i| {
            acc.rotate_left(7) ^ self.values[i]
        })
    }

    fn fill<T: Table>(&self, table: &mut T, keys: &mut Vec<T::Key>) -> Result<()> {
        for &value in &self.values {
            keys.push(table.insert(black_box(value))?);
        }
        Ok(())
    }

    fn read_for<T: Table>(&self, iterations: usize) -> Check {
        let items = self.values.len();
        let mut table = T::with_capacity(items)?;
        let mut keys = Vec::with_capacity(items);
        self.fill(&mut table, &mut keys)?;
        let units = match self.case {
            Case::Stale => {
                for &k in &keys {
                    table
                        .remove(k)
                        .ok_or_else(|| Error::other("missing old key"))?;
                }
                for &value in &self.values {
                    black_box(table.insert(value)?);
                }
                items as u64
            }
            Case::Scan(scan) => {
                let mut alive = items;
                for (i, &key) in keys.iter().enumerate() {
                    if !scan.keep(i, items) {
                        table
                            .remove(key)
                            .ok_or_else(|| Error::other("unexpected hole"))?;
                        alive -= 1;
                    }
                }
                alive as u64
            }
            _ => items as u64,
        };
        let mut digest = 0;
        let start = Instant::now();
        for _ in 0..iterations {
            let table = black_box(&table);
            digest = black_box(match self.case {
                Case::Scan(_) => table.sum(),
                Case::Hit => self.order.iter().try_fold(0, |sum, &index| {
                    table
                        .get(black_box(keys[index]))
                        .map(|value| fold(sum, value))
                        .ok_or_else(|| Error::other("live key not found"))
                })?,
                Case::Stale => {
                    if self
                        .order
                        .iter()
                        .any(|&i| table.get(black_box(keys[i])).is_some())
                    {
                        return Err(Error::other("stale key found"));
                    }
                    0
                }
                _ => return Err(Error::other("unexpected read case")),
            });
        }
        Ok((
            Datum {
                digest,
                units_per_iter: units,
            },
            start.elapsed(),
        ))
    }

    fn special<T: Table>(&self, iterations: usize) -> Check {
        let items = self.values.len();
        let mut table = T::with_capacity(items)?;
        let mut keys = Vec::with_capacity(items);
        if !matches!(self.case, Case::ClearEmpty(false)) {
            self.fill(&mut table, &mut keys)?;
        }
        if matches!(self.case, Case::ClearEmpty(true)) {
            table.clear();
        }
        let mut digest = 0;
        let now = Instant::now();
        for _ in 0..iterations {
            let t = black_box(&mut table);
            digest = black_box(match self.case {
                Case::Count => t.count_cursor() as u64,
                Case::CursorLen => t.len_cursor() as u64,
                Case::ClearEmpty(_) => {
                    t.clear();
                    0
                }
                Case::Pair => self
                    .order
                    .iter()
                    .enumerate()
                    .try_fold(0, |sum, (j, &idx)| {
                        let a = black_box(keys[idx]);
                        let b = black_box(keys[self.order[if j + 1 == items { 0 } else { j + 1 }]]);
                        t.pair(a, b)
                            .map(|v| fold(sum, v))
                            .ok_or_else(|| Error::other("live pair absent"))
                    })?,
                _ => return Err(Error::other("unexpected special case")),
            });
        }
        let elapsed = now.elapsed();
        if matches!(self.case, Case::ClearEmpty(_)) && table.count_cursor() != 0 {
            return Err(Error::other("clear left live entries"));
        }
        Ok((
            Datum {
                digest,
                units_per_iter: if matches!(self.case, Case::Pair) {
                    items as u64
                } else {
                    1
                },
            },
            elapsed,
        ))
    }

    fn write_for<T: Table>(&self, iterations: usize) -> Check {
        let items = self.values.len();
        let mut elapsed = Duration::ZERO;
        let mut digest = 0;
        let mut keys = Vec::with_capacity(items);
        for _ in 0..iterations {
            keys.clear();
            if matches!(self.case, Case::GrowthInsert) {
                let start = Instant::now();
                let mut table = T::with_capacity(0)?;
                self.fill(&mut table, &mut keys)?;
                elapsed += start.elapsed();
                digest = Self::check_keys::<T>(&table, &keys)?;
                continue;
            }
            let mut table = T::with_capacity(items)?;
            if matches!(self.case, Case::ReserveInsert) {
                let start = Instant::now();
                self.fill(&mut table, &mut keys)?;
                elapsed += start.elapsed();
                digest = Self::check_keys::<T>(&table, &keys)?;
                continue;
            }
            self.fill(&mut table, &mut keys)?;
            let start = Instant::now();
            digest = self.rewrite(&mut table, &mut keys)?;
            elapsed += start.elapsed();
            if matches!(self.case, Case::ClearRefill)
                && keys.iter().any(|&key| table.get(key).is_some())
            {
                return Err(Error::other("clear left a matching old key"));
            }
            // The clear-and-refill digest checks the new table outside the timed span.
            if matches!(self.case, Case::ClearRefill) {
                digest = table.sum();
            }
        }
        Ok((
            Datum {
                digest,
                units_per_iter: items as u64,
            },
            elapsed,
        ))
    }

    fn check_keys<T: Table>(table: &T, keys: &[T::Key]) -> Result<u64> {
        let mut digest = 0;
        for &key in keys {
            digest = fold(
                digest,
                table
                    .get(key)
                    .ok_or_else(|| Error::other("new key absent"))?,
            );
        }
        Ok(digest)
    }

    fn rewrite<T: Table>(&self, table: &mut T, keys: &mut [T::Key]) -> Result<u64> {
        if matches!(self.case, Case::ClearRefill) {
            table.clear();
            for &value in &self.values {
                black_box(table.insert(black_box(value))?);
            }
            return Ok(0);
        }
        let mut digest = 0;
        for &position in &self.order {
            let position = if matches!(self.case, Case::ChurnHot) {
                0
            } else {
                position
            };
            let value = table
                .remove(black_box(keys[position]))
                .ok_or_else(|| Error::other("replacement key absent"))?;
            keys[position] = table.insert(black_box(value))?;
            digest = fold(digest, value);
        }
        Ok(digest)
    }

    fn measure<T: Table>(&self, iterations: usize) -> Check {
        match self.case {
            Case::Count | Case::CursorLen | Case::ClearEmpty(_) | Case::Pair => {
                self.special::<T>(iterations)
            }
            Case::Hit | Case::Stale | Case::Scan(_) => self.read_for::<T>(iterations),
            _ => self.write_for::<T>(iterations),
        }
    }
}

impl Timing {
    pub fn run(config: &BenchConfig, output: &mut Output) -> Result<()> {
        let inputs = config.inputs();
        let items = match (inputs.size.as_str(), inputs.items) {
            ("smoke", None) => 128,
            ("small", None) => 4096,
            ("custom", Some(n @ 1..=65_536)) => n,
            _ => {
                return Err(Error::other(
                    "use smoke, small or explicit items up to 65536",
                ));
            }
        };
        for &seed in &inputs.seeds {
            for case in CASES {
                let trace = Trace::new(case, seed, items);
                let expected = trace.expected();
                let work = Workload {
                    id: case.id(),
                    lane: Stage::Timing,
                    seed,
                    items: items as u64,
                    unit: case.unit(),
                    setup: case.setup(),
                    allocator: "System; default allocate/copy/release on both sides",
                    trace_digest: trace.trace_digest(),
                    expected,
                    comparison: Comparison::Paired("slotmap-1.1.1-basic"),
                };
                match inputs.stage {
                    Stage::Plan => output.plan(config, &work)?,
                    Stage::Verify => {
                        let (reference, _) = trace.measure::<Basic>(1)?;
                        if reference.units_per_iter != expected.units_per_iter
                            || reference.digest != expected.digest
                        {
                            return Err(Error::other("upstream disagrees with trace oracle"));
                        }
                        output.check(&work, trace.measure::<Direct>(1)?.0)?;
                    }
                    Stage::Timing => output.execute_timed(
                        config,
                        &work,
                        |n| trace.measure::<Basic>(n),
                        |n| trace.measure::<Direct>(n),
                    )?,
                    _ => return Err(Error::other("unsupported timing part lane")),
                }
            }
        }
        Ok(())
    }
}
