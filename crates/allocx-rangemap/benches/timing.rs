use std::{
    hint::black_box,
    io::{Error, Result},
    ops::Range,
    time::{Duration, Instant},
};

use allocx_bench::{BenchConfig, Comparison, Datum, HostSystem, Output, Stage, Workload};
use allocx_rangemap::RangeMap;
use rangemap::RangeMap as Reference;

type Check = Result<(Datum, Duration)>;

const IDS: [&str; 16] = [
    "rangemap.point-hit",
    "rangemap.point-miss",
    "rangemap.point-end",
    "rangemap.overlap-0",
    "rangemap.overlap-1",
    "rangemap.overlap-16",
    "rangemap.overlap-all",
    "rangemap.gaps-short",
    "rangemap.gaps-long",
    "rangemap.sparse-insert",
    "rangemap.equal-bridge",
    "rangemap.erase-all",
    "rangemap.hot-edit",
    "rangemap.fragment",
    "rangemap.no-change",
    "rangemap.wide-hot",
];

trait Table<const W: usize>: Sized {
    fn empty(limit: usize) -> Self;

    fn put(&mut self, r: Range<u32>, v: u64);

    fn erase(&mut self, r: Range<u32>);

    fn at(&self, k: u32) -> u64;

    fn scan(&self, r: Range<u32>, gaps: bool) -> u64;
}

fn row(sum: u64, r: Range<u32>, v: u64) -> u64 {
    sum.rotate_left(17)
        .wrapping_add(((r.start as u64) << 32) ^ u64::from(r.end) ^ v.rotate_left(7))
}

struct Direct<const W: usize>(RangeMap<u32, [u64; W], HostSystem>);

struct Up<const W: usize>(Reference<u32, [u64; W]>);

struct Grid(Vec<Option<u64>>);

impl<const W: usize> Table<W> for Direct<W> {
    fn empty(_: usize) -> Self {
        Self(RangeMap::new_in(HostSystem))
    }

    fn put(&mut self, r: Range<u32>, v: u64) {
        self.0.try_assign(r, [v; W]).expect("host memory");
    }

    fn erase(&mut self, r: Range<u32>) {
        self.0.try_erase(r).expect("host memory");
    }

    fn at(&self, k: u32) -> u64 {
        self.0.value_at(&k).map_or(0, |v| v[0])
    }

    fn scan(&self, r: Range<u32>, gaps: bool) -> u64 {
        if gaps {
            self.0
                .gaps_within(&r.start..&r.end)
                .expect("ordered")
                .fold(0, |s, i| row(s, *i.start..*i.end, 0))
        } else {
            self.0
                .overlapping(&r.start..&r.end)
                .expect("ordered")
                .fold(0, |s, i| row(s, *i.start..*i.end_exclusive, i.value[0]))
        }
    }
}

impl<const W: usize> Table<W> for Up<W> {
    fn empty(_: usize) -> Self {
        Self(Reference::new())
    }

    fn put(&mut self, r: Range<u32>, v: u64) {
        self.0.insert(r, [v; W]);
    }

    fn erase(&mut self, r: Range<u32>) {
        self.0.remove(r);
    }

    fn at(&self, k: u32) -> u64 {
        self.0.get(&k).map_or(0, |v| v[0])
    }

    fn scan(&self, r: Range<u32>, gaps: bool) -> u64 {
        if gaps {
            self.0.gaps(&r).fold(0, |s, i| row(s, i, 0))
        } else {
            self.0
                .overlapping(r)
                .fold(0, |s, (i, v)| row(s, i.clone(), v[0]))
        }
    }
}

impl<const W: usize> Table<W> for Grid {
    fn empty(limit: usize) -> Self {
        Self(vec![None; limit])
    }

    fn put(&mut self, r: Range<u32>, v: u64) {
        self.0[r.start as usize..r.end as usize].fill(Some(v));
    }

    fn erase(&mut self, r: Range<u32>) {
        self.0[r.start as usize..r.end as usize].fill(None);
    }

    fn at(&self, k: u32) -> u64 {
        self.0[k as usize].unwrap_or(0)
    }

    fn scan(&self, r: Range<u32>, gaps: bool) -> u64 {
        let mut i = 0;
        let mut sum = 0;
        while i < self.0.len() {
            let a = i;
            let v = self.0[i];
            i += 1;
            while i < self.0.len() && self.0[i] == v {
                i += 1;
            }
            let a = a as u32;
            let b = i as u32;
            if a < r.end && b > r.start && gaps == v.is_none() {
                let bounds = if gaps {
                    a.max(r.start)..b.min(r.end)
                } else {
                    a..b
                };
                sum = row(sum, bounds, v.unwrap_or(0));
            }
        }
        sum
    }
}

struct Trace {
    case: usize,
    n: u32,
    seed: u64,
    order: Vec<u32>,
}

impl Trace {
    fn new(case: usize, n: u32, seed: u64) -> Self {
        let mut order: Vec<_> = (0..n).collect();
        let mut x = seed;
        for i in (1..order.len()).rev() {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
            order.swap(i, x as usize % (i + 1));
        }
        Self {
            case,
            n,
            seed,
            order,
        }
    }

    fn value(&self, i: u32) -> u64 {
        (self.seed ^ u64::from(i)).wrapping_rem(7) + 1
    }

    fn table<const W: usize, T: Table<W>>(&self) -> T {
        let mut t = T::empty((self.n * 4 + 4) as usize);
        if self.case == 13 {
            t.put(0..self.n * 4, 88);
        } else if self.case != 9 {
            for i in 0..self.n {
                t.put(
                    i * 4..i * 4 + 2,
                    if self.case == 10 { 7 } else { self.value(i) },
                );
            }
        }
        t
    }

    fn units(&self) -> u64 {
        match self.case {
            6 | 8 | 11 => 1,
            10 => u64::from(self.n / 2),
            12 | 15 => u64::from(self.n.min(32)),
            _ => u64::from(self.n),
        }
    }

    fn query<const W: usize, T: Table<W>>(&self, t: &T) -> Result<u64> {
        if self.case == 6 || self.case == 8 {
            return Ok(t.scan(0..self.n * 4, self.case == 8));
        }
        self.order.iter().try_fold(0_u64, |s, &i| {
            let k = 4 * black_box(i);
            let x = match self.case {
                0 => t.at(k + 1),
                1 => t.at(k + 3),
                2 => t.at(k + 2),
                3 => t.scan(k + 2..k + 4, false),
                4 => t.scan(k..k + 1, false),
                5 => {
                    let start = k.min((self.n - 16) * 4);
                    t.scan(start..start + 64, false)
                }
                7 => t.scan(k + 1..k + 5, true),
                _ => return Err(Error::other("unknown read trace")),
            };
            Ok(s.rotate_left(3).wrapping_add(x))
        })
    }

    fn edit<const W: usize, T: Table<W>>(&self, t: &mut T) -> Result<()> {
        match self.case {
            9 => {
                for i in 0..self.n {
                    t.put(i * 4..i * 4 + 2, self.value(i));
                }
            }
            10 => {
                for i in (0..self.n).step_by(2) {
                    t.put(i * 4 + 2..i * 4 + 4, 7);
                }
            }
            11 => t.erase(0..self.n * 4),
            12 | 15 => {
                for (j, i) in self.order.iter().take(self.n.min(32) as usize).enumerate() {
                    let k = (i % 8) * 4;
                    t.put(k..k + 1, 100 + j as u64);
                }
            }
            13 => {
                for &i in &self.order {
                    t.erase(i * 4 + 1..i * 4 + 2);
                }
            }
            14 => {
                for &i in &self.order {
                    t.put(i * 4..i * 4 + 1, self.value(i));
                }
            }
            _ => return Err(Error::other("unknown edit trace")),
        }
        Ok(())
    }

    fn measure<const W: usize, T: Table<W>>(&self, it: usize) -> Check {
        let mut elapsed = Duration::ZERO;
        let mut digest = 0;
        if self.case <= 8 {
            let t = self.table::<W, T>();
            let start = Instant::now();
            for _ in 0..it {
                digest = black_box(self.query::<W, T>(black_box(&t))?);
            }
            elapsed = start.elapsed();
        } else {
            for _ in 0..it {
                let mut t = self.table::<W, T>();
                let start = Instant::now();
                self.edit::<W, T>(black_box(&mut t))?;
                elapsed += start.elapsed();
                digest = black_box(t.scan(0..self.n * 4 + 4, false));
            }
        }
        Ok((
            Datum {
                digest,
                units_per_iter: self.units(),
            },
            elapsed,
        ))
    }

    fn lane<const W: usize>(&self, config: &BenchConfig, output: &mut Output) -> Result<()> {
        let input = config.inputs();
        let expected = self.measure::<W, Grid>(1)?.0;
        let work = Workload {
            id: IDS[self.case],
            lane: Stage::Timing,
            seed: self.seed,
            items: u64::from(self.n),
            unit: "operation",
            setup: "seeded sparse runs, setup and cleanup outside timed window; 1- or 32-word payload",
            allocator: "System on both sides; external tree uses Global",
            trace_digest: self
                .order
                .iter()
                .fold(self.case as u64, |a, &v| a.rotate_left(7) ^ u64::from(v)),
            expected,
            comparison: Comparison::Paired("rangemap-1.9.0"),
        };
        match input.stage {
            Stage::Plan => output.plan(config, &work),
            Stage::Verify => {
                let result = self.measure::<W, Up<W>>(1)?.0;
                if result.digest != expected.digest
                    || result.units_per_iter != expected.units_per_iter
                {
                    return Err(Error::other("upstream disagrees with point grid"));
                }
                output.check(&work, self.measure::<W, Direct<W>>(1)?.0)
            }
            Stage::Timing => output.execute_timed(
                config,
                &work,
                |n| self.measure::<W, Up<W>>(n),
                |n| self.measure::<W, Direct<W>>(n),
            ),
            _ => Err(Error::other("unexpected timing lane")),
        }
    }
}

pub struct Timing;

impl Timing {
    pub fn run(config: &BenchConfig, output: &mut Output) -> Result<()> {
        let input = config.inputs();
        let n = match (input.size.as_str(), input.items) {
            ("smoke", None) => 32,
            ("small", None) => 256,
            ("custom", Some(v @ 16..=4096)) if v % 2 == 0 => v as u32,
            _ => return Err(Error::other("use smoke, small or even 16..4096 items")),
        };
        for &seed in &input.seeds {
            for case in 0..IDS.len() {
                let t = Trace::new(case, n, seed);
                if case == 15 {
                    t.lane::<32>(config, output)?
                } else {
                    t.lane::<1>(config, output)?
                }
            }
        }
        Ok(())
    }
}
