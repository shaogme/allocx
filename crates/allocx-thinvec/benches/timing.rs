use allocx_bench::{BenchConfig, Comparison, Datum, HostSystem, Output, Stage, Workload};
use allocx_core::Release;
use allocx_thinvec::ThinVec;
use allocx_vec::Vec as Fat;
use std::{
    hint::black_box,
    io::{Error, Result},
    time::{Duration, Instant},
};
use thin_vec::ThinVec as Mozilla;

trait Sequence: Sized {
    fn empty() -> Self;

    fn known(n: usize) -> Self;

    fn push(&mut self, x: u64);

    fn pop(&mut self) -> Option<u64>;

    fn clear(&mut self);

    fn view(&self) -> &[u64];

    fn duplicate(&self) -> Self;
}

static HOST: HostSystem = HostSystem;

fn dynamic() -> &'static dyn Release {
    black_box(&HOST as &dyn Release)
}

macro_rules! sequence {
    ($seq:ident,$allocator:ty,$endpoint:expr) => {
        impl Sequence for $seq<u64, $allocator> {
            fn empty() -> Self {
                Self::new_in($endpoint)
            }
            fn known(n: usize) -> Self {
                Self::try_with_capacity_in(n, $endpoint).expect("known small batch")
            }
            fn push(&mut self, x: u64) {
                self.try_push(x).expect("bounded host input");
            }
            fn pop(&mut self) -> Option<u64> {
                self.pop()
            }
            fn clear(&mut self) {
                self.clear();
            }
            fn view(&self) -> &[u64] {
                self.as_slice()
            }
            fn duplicate(&self) -> Self {
                self.try_clone_in($endpoint).expect("copy small payload")
            }
        }
    };
}

sequence!(Fat, HostSystem, HostSystem);
sequence!(ThinVec, HostSystem, HostSystem);
sequence!(Fat, &'static dyn Release, dynamic());
sequence!(ThinVec, &'static dyn Release, dynamic());

impl Sequence for Mozilla<u64> {
    fn empty() -> Self {
        Self::new()
    }

    fn known(n: usize) -> Self {
        Self::with_capacity(n)
    }

    fn push(&mut self, x: u64) {
        self.push(x);
    }

    fn pop(&mut self) -> Option<u64> {
        self.pop()
    }

    fn clear(&mut self) {
        self.clear();
    }

    fn view(&self) -> &[u64] {
        self.as_slice()
    }

    fn duplicate(&self) -> Self {
        self.clone()
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Kind {
    Empty,
    Sparse,
    Half,
    Dense,
    Retained,
    Length,
    Scan,
    Grow,
    Reserved,
    Pop,
    Move,
    Clone,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Against {
    Fat,
    Dynamic,
    Mozilla,
}

#[derive(Copy, Clone)]
struct Case {
    id: &'static str,
    kind: Kind,
    against: Against,
}

impl Case {
    const fn new(id: &'static str, kind: Kind, against: Against) -> Self {
        Self { id, kind, against }
    }

    fn length(self, i: usize, n: usize) -> usize {
        match self.kind {
            Kind::Empty => 0,
            Kind::Sparse if i.is_multiple_of(10) => 1,
            Kind::Half | Kind::Length | Kind::Clone | Kind::Move if i.is_multiple_of(2) => 4,
            Kind::Dense | Kind::Retained if !i.is_multiple_of(10) => 16,
            Kind::Scan => n,
            Kind::Grow | Kind::Reserved | Kind::Pop => i % 16 + 1,
            _ => 0,
        }
    }

    fn readonly(self) -> bool {
        matches!(self.kind, Kind::Length | Kind::Scan | Kind::Retained)
    }

    fn input(self, i: usize, j: usize, seed: u64) -> u64 {
        seed.wrapping_add((i as u64) * 97)
            .rotate_left((j % 64) as u32)
            ^ (j as u64)
    }

    fn make<S: Sequence>(self, i: usize, n: usize, seed: u64) -> S {
        let len = self.length(i, n);
        let mut s = if self.kind == Kind::Grow {
            S::empty()
        } else {
            S::known(len)
        };
        for j in 0..len {
            s.push(self.input(i, j, seed));
        }
        s
    }

    fn hosts(self, n: usize) -> usize {
        if self.kind == Kind::Scan { 4 } else { n }
    }

    fn expected(self, n: usize, seed: u64) -> Datum {
        let hosts = self.hosts(n);
        let mut digest = 0u64;
        for i in 0..hosts {
            let len = self.length(i, n);
            if self.kind == Kind::Scan || self.kind == Kind::Pop {
                for j in 0..len {
                    digest = digest.wrapping_add(self.input(i, j, seed));
                }
            } else if self.kind != Kind::Retained {
                digest = digest.wrapping_add(len as u64);
            }
        }
        let units = if self.kind == Kind::Scan {
            hosts * n
        } else {
            hosts
        };
        Datum {
            units_per_iter: units as u64,
            digest,
        }
    }

    fn sampler<S: Sequence>(self, n: usize, seed: u64, reps: usize) -> Result<(Datum, Duration)> {
        let hosts = self.hosts(n);
        let order = |j: usize| (j.wrapping_mul(61).wrapping_add(seed as usize)) % hosts;
        let mut elapsed = Duration::ZERO;
        let mut digest = 0;
        if self.readonly() {
            let mut rows: Vec<S> = (0..hosts).map(|i| self.make(i, n, seed)).collect();
            if self.kind == Kind::Retained {
                for row in &mut rows {
                    row.clear();
                }
            }
            let start = Instant::now();
            for _ in 0..reps {
                digest = 0u64;
                let data = black_box(&rows);
                for j in 0..hosts {
                    let row = &data[if self.kind == Kind::Length {
                        order(j)
                    } else {
                        j
                    }];
                    if self.kind == Kind::Scan {
                        digest = row.view().iter().fold(digest, |x, y| x.wrapping_add(*y));
                    } else {
                        digest = digest.wrapping_add(row.view().len() as u64);
                    }
                }
                black_box(digest);
            }
            elapsed += start.elapsed();
        } else {
            for _ in 0..reps {
                let mut rows: Vec<S> = Vec::with_capacity(hosts);
                if matches!(self.kind, Kind::Pop | Kind::Clone | Kind::Move) {
                    rows.extend((0..hosts).map(|i| self.make(i, n, seed)));
                }
                let mut target = Vec::with_capacity(hosts);
                let start = Instant::now();
                match self.kind {
                    Kind::Clone => {
                        target.extend(black_box(&rows).iter().map(Sequence::duplicate));
                    }
                    Kind::Move => {
                        for row in black_box(&mut rows).drain(..) {
                            target.push(black_box(row));
                        }
                    }
                    Kind::Pop => {
                        digest = 0u64;
                        for row in black_box(&mut rows) {
                            while let Some(x) = row.pop() {
                                digest = digest.wrapping_add(x);
                            }
                        }
                    }
                    _ => {
                        for i in 0..hosts {
                            target.push(self.make(i, n, seed));
                        }
                    }
                }
                elapsed += start.elapsed();
                if self.kind != Kind::Pop {
                    digest = black_box(&target)
                        .iter()
                        .map(|s| s.view().len() as u64)
                        .sum();
                }
                black_box(digest);
            }
        }
        let units = if self.kind == Kind::Scan {
            hosts * n
        } else {
            hosts
        };
        Ok((
            Datum {
                units_per_iter: units as u64,
                digest,
            },
            elapsed,
        ))
    }
}

const CASES: [Case; 15] = [
    Case::new("thinvec.empty", Kind::Empty, Against::Fat),
    Case::new("thinvec.sparse-one", Kind::Sparse, Against::Fat),
    Case::new("thinvec.half-four", Kind::Half, Against::Fat),
    Case::new("thinvec.dense-sixteen", Kind::Dense, Against::Fat),
    Case::new("thinvec.cleared-len", Kind::Retained, Against::Fat),
    Case::new("thinvec.random-len", Kind::Length, Against::Fat),
    Case::new("thinvec.long-scan", Kind::Scan, Against::Fat),
    Case::new("thinvec.grow", Kind::Grow, Against::Fat),
    Case::new("thinvec.reserved", Kind::Reserved, Against::Fat),
    Case::new("thinvec.pop", Kind::Pop, Against::Fat),
    Case::new("thinvec.move", Kind::Move, Against::Fat),
    Case::new("thinvec.clone", Kind::Clone, Against::Fat),
    Case::new("thinvec.dynamic-grow", Kind::Grow, Against::Dynamic),
    Case::new("thinvec.upstream-grow", Kind::Grow, Against::Mozilla),
    Case::new("thinvec.upstream-len", Kind::Length, Against::Mozilla),
];

pub struct Timing;

impl Timing {
    pub fn run(cfg: &BenchConfig, out: &mut Output) -> Result<()> {
        let args = cfg.inputs();
        let n = match (args.size.as_str(), args.items) {
            ("smoke", None) => 32,
            ("small", None) => 256,
            ("custom", Some(n)) if n.is_power_of_two() && n <= 65536 => n,
            _ => {
                return Err(Error::other(
                    "smoke/small or a power-of-two custom size up to 65536",
                ));
            }
        };
        for &seed in &args.seeds {
            for c in CASES {
                let expected = c.expected(n, seed);
                let compare = match c.against {
                    Against::Fat => "allocx-vec",
                    Against::Dynamic => "allocx-vec-dyn",
                    Against::Mozilla => "thin-vec-0.2.21",
                };
                let work = Workload {
                    id: c.id,
                    lane: Stage::Timing,
                    seed,
                    items: n as u64,
                    unit: if c.kind == Kind::Scan { "u64" } else { "host" },
                    setup: match c.kind {
                        Kind::Length | Kind::Retained => "prefilled hosts; read lengths only",
                        Kind::Scan => "linear initialized u64 scan, setup excluded",
                        Kind::Move | Kind::Clone | Kind::Pop => {
                            "prefill hosts; measure named operation only"
                        }
                        _ => {
                            "construct/push hosts into preallocated outer storage; destruction excluded"
                        }
                    },
                    allocator: if c.against == Against::Mozilla {
                        "allocx HostSystem copy/release versus upstream global allocator native realloc"
                    } else {
                        "HostSystem; allocx containers use same policy and endpoint"
                    },
                    trace_digest: seed ^ (n as u64).rotate_left(13) ^ (c.kind as u64),
                    expected,
                    comparison: Comparison::Paired(compare),
                };
                let r = |k| match c.against {
                    Against::Fat => c.sampler::<Fat<u64, HostSystem>>(n, seed, k),
                    Against::Dynamic => c.sampler::<Fat<u64, &dyn Release>>(n, seed, k),
                    Against::Mozilla => c.sampler::<Mozilla<u64>>(n, seed, k),
                };
                let x = |k| {
                    if c.against == Against::Dynamic {
                        c.sampler::<ThinVec<u64, &dyn Release>>(n, seed, k)
                    } else {
                        c.sampler::<ThinVec<u64, HostSystem>>(n, seed, k)
                    }
                };
                match args.stage {
                    Stage::Plan => out.plan(cfg, &work)?,
                    Stage::Verify => {
                        let a = r(1)?.0;
                        if a.digest != expected.digest
                            || a.units_per_iter != expected.units_per_iter
                        {
                            return Err(Error::other("reference disagrees with trace oracle"));
                        }
                        out.check(&work, x(1)?.0)?
                    }
                    Stage::Timing => out.execute_timed(cfg, &work, r, x)?,
                    _ => return Err(Error::other("wrong timing lane")),
                }
            }
        }
        Ok(())
    }
}
