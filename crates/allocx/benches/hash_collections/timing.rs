use crate::{
    adapters::{LocalMap, LocalSet, StdMap, StdSet, Table},
    traces::{Case, Generator, Trace},
};
use std::{hint::black_box, time::Instant};

pub(crate) struct Clock {
    floor_ns: u128,
    cycles: usize,
}

pub(crate) struct Cell {
    pub(crate) id: String,
    pub(crate) n: usize,
    pub(crate) seed: u64,
    pub(crate) signature: u64,
    pub(crate) units: usize,
}

struct Reading {
    ns: u128,
    reps: usize,
}

impl Clock {
    pub(crate) fn new(floor_ns: u128, cycles: usize) -> Self {
        assert!(cycles > 0);
        Self { floor_ns, cycles }
    }

    pub(crate) fn verifying(&self) -> bool {
        self.floor_ns == 0
    }

    pub(crate) fn header(&self) {
        if self.floor_ns == 0 {
            println!("id,n,seed,signature,units,digest");
        } else {
            println!("id,n,seed,signature,units,phase,index,order,ra,rb,a_ns,b_ns,retries");
        }
    }

    pub(crate) fn core(&self, tr: &Trace, scale: usize) {
        for &c in Generator::cases(scale) {
            self.case::<StdMap, LocalMap>(tr, scale, c);
            self.case::<StdSet, LocalSet>(tr, scale, c);
        }
    }

    fn case<A: Table, B: Table>(&self, tr: &Trace, scale: usize, case: Case) {
        assert_eq!(A::KIND, B::KIND);
        let cell = Cell {
            id: format!("core.{}.{case:?}.{scale}", A::KIND),
            n: tr.keys.len(),
            seed: tr.seed,
            signature: tr.signature,
            units: tr.keys.len(),
        };
        self.run(
            cell,
            || {
                let digest = A::verify(tr, case);
                assert_eq!(digest, B::verify(tr, case));
                digest
            },
            |x, reps| {
                if x {
                    Self::time::<B>(tr, case, reps)
                } else {
                    Self::time::<A>(tr, case, reps)
                }
            },
        );
    }

    fn time<T: Table>(tr: &Trace, case: Case, reps: usize) -> u128 {
        match case {
            Case::Hit | Case::Miss | Case::Scan => {
                let table = T::build(tr, true);
                let input = if case == Case::Hit {
                    &tr.hits
                } else {
                    &tr.miss
                };
                let now = Instant::now();
                if case == Case::Scan {
                    for _ in 0..reps {
                        black_box(black_box(&table).sum());
                    }
                } else {
                    for _ in 0..reps {
                        black_box(black_box(&table).queries(black_box(input)));
                    }
                }
                now.elapsed().as_nanos()
            }
            Case::Reserve | Case::Grow => {
                let now = Instant::now();
                for _ in 0..reps {
                    drop(black_box(T::build(black_box(tr), case == Case::Reserve)));
                }
                now.elapsed().as_nanos()
            }
            Case::Repeat | Case::Churn => {
                let mut total = 0;
                for _ in 0..reps {
                    let mut table = T::build(tr, true);
                    let now = Instant::now();
                    black_box(table.edits(black_box(tr), case));
                    total += now.elapsed().as_nanos();
                    black_box(&table);
                }
                total
            }
        }
    }

    fn grow(&self, r: &Reading) -> usize {
        let estimate = r.reps as u128 * self.floor_ns * 6 / (5 * r.ns.max(1));
        usize::try_from(estimate)
            .expect("batch size overflow")
            .clamp(r.reps + 1, r.reps * 32)
    }

    fn calibrate(&self, mut run: impl FnMut(usize) -> u128) -> usize {
        let mut reps = 1;
        for _ in 0..12 {
            let ns = run(reps);
            if ns >= self.floor_ns {
                return reps;
            }
            reps = self.grow(&Reading { ns, reps });
        }
        panic!("failed to calibrate workload");
    }

    pub(crate) fn run(
        &self,
        cell: Cell,
        check: impl FnOnce() -> u64,
        mut measure: impl FnMut(bool, usize) -> u128,
    ) {
        let Cell {
            id,
            n,
            seed,
            signature,
            units,
        } = cell;
        let prefix = format!("{id},{n},{seed},{signature:016x},{units}");
        if self.floor_ns == 0 {
            println!("{prefix},{:016x}", check());
            return;
        }
        for local in [false, true] {
            black_box(measure(local, 1));
        }
        let mut repeats = [
            self.calibrate(|r| measure(false, r)),
            self.calibrate(|r| measure(true, r)),
        ];
        for phase in ["AA", "XX", "AX"] {
            let cycles = self.cycles * if phase == "AX" { 2 } else { 1 };
            for index in 0..cycles * 2 {
                let mut retries = 0;
                let (l, r) = (phase == "XX", phase != "AA");
                let forward = index.is_multiple_of(2);
                let order = if forward { "AB" } else { "BA" };
                loop {
                    let mut read = |x: bool| {
                        let reps = repeats[usize::from(x)];
                        Reading {
                            ns: measure(x, reps),
                            reps,
                        }
                    };
                    let (a, b) = if forward {
                        (read(l), read(r))
                    } else {
                        let b = read(r);
                        (read(l), b)
                    };
                    if a.ns >= self.floor_ns && b.ns >= self.floor_ns {
                        println!(
                            "{prefix},{phase},{index},{order},{},{},{},{},{retries}",
                            a.reps, b.reps, a.ns, b.ns
                        );
                        break;
                    }
                    // Never keep the fast side of a rejected pair.
                    for (x, reading) in [(l, a), (r, b)] {
                        if reading.ns < self.floor_ns {
                            let k = usize::from(x);
                            repeats[k] = repeats[k].max(self.grow(&reading));
                        }
                    }
                    retries += 1;
                    assert!(retries < 12, "unstable batch length");
                }
            }
        }
    }
}
