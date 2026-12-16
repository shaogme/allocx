use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload};
use std::{cell::RefCell, time::Duration};

#[cfg(not(feature = "panic-api"))]
use crate::{
    adapters::{LocalMap, LocalSet, StdMap, StdSet, Table},
    traces::{Case, Generator, Trace},
};
#[cfg(not(feature = "panic-api"))]
use std::{hint::black_box, time::Instant};

pub(crate) struct Clock<'a> {
    config: &'a BenchConfig,
    out: &'a mut Output,
}

pub(crate) struct Cell {
    pub(crate) id: String,
    pub(crate) n: usize,
    pub(crate) seed: u64,
    pub(crate) signature: u64,
    pub(crate) units: usize,
}

fn boundary(cell: &Cell) -> (&'static str, &'static str) {
    let id = &cell.id;
    if id.starts_with("collect.") {
        (
            "table",
            "default fixed builder, FromIterator including drop",
        )
    } else if id.contains(".Churn.") {
        (
            "rotation",
            "prefilled; delete + insert + hit + miss, including rebuild",
        )
    } else if id.contains(".Reserve.") || id.contains(".Grow.") {
        ("input", "build and drop, explicit reserve only for Reserve")
    } else if id.contains(".Scan.") {
        ("live-item", "prefilled; scan entire table")
    } else if id.contains(".Repeat.") {
        ("input", "prefilled; replace or reject duplicate")
    } else if id.contains(".many.") || id.contains("map.disjoint.") {
        (
            "batch",
            "prefilled; one batch, std many uses individual gets",
        )
    } else if id.starts_with("api.set.") && id.ends_with("first") {
        (
            "table",
            "build then stop after first item; consume-first drops rest",
        )
    } else if id.starts_with("api.set.") && id.matches('.').count() == 4 {
        (
            "call",
            "prefilled sets; consume operation, prefix limited to eight",
        )
    } else if matches!(
        id.as_str(),
        "api.set.drop" | "api.set.extend" | "api.set.from-iter"
    ) {
        ("input", "initially empty; drop includes construction")
    } else if id == "api.map.shrink" {
        ("input", "prefilled; retain 10 percent then shrink")
    } else if id.starts_with("api.") {
        (
            "input",
            "prefilled; per original input, excluding final teardown",
        )
    } else if id == "layout.builder.random" {
        (
            "query",
            "prefilled; one shared RandomState clone per process only",
        )
    } else {
        ("query", "prefilled; precomputed query keys")
    }
}

impl<'a> Clock<'a> {
    pub(crate) fn new(config: &'a BenchConfig, out: &'a mut Output) -> Self {
        Self { config, out }
    }

    #[cfg(not(feature = "panic-api"))]
    pub(crate) fn verifying(&self) -> bool {
        self.config.inputs().stage == Stage::Verify
    }

    pub(crate) fn run(
        &mut self,
        cell: Cell,
        check: impl FnOnce() -> u64,
        measure: impl FnMut(bool, usize) -> (u64, Duration),
    ) {
        let (unit, setup) = boundary(&cell);
        let datum = |digest| Datum {
            units_per_iter: cell.units as u64,
            digest,
        };
        let work = Workload {
            id: &cell.id,
            lane: Stage::Timing,
            seed: cell.seed,
            items: cell.n as u64,
            unit,
            setup,
            allocator: "HostSystem vs std System",
            trace_digest: cell.signature,
            expected: datum(check()),
            comparison: Comparison::Paired("std"),
        };
        // Some disjoint-batch kernels need exclusive access to both prepared maps.
        // The harness alternates these callbacks; a borrow never spans two calls.
        let measure = RefCell::new(measure);
        let arm = |local, n| {
            let (digest, duration) = measure.borrow_mut()(local, n);
            Ok((datum(digest), duration))
        };
        let result = match self.config.inputs().stage {
            Stage::Plan => self.out.plan(self.config, &work),
            Stage::Verify => {
                let (reference, _) = arm(false, 1).expect("single verification iteration");
                let (candidate, _) = arm(true, 1).expect("single verification iteration");
                assert_eq!(reference.digest, candidate.digest, "{}", cell.id);
                self.out.check(&work, candidate)
            }
            Stage::Timing => {
                self.out
                    .execute_timed(self.config, &work, |n| arm(false, n), |n| arm(true, n))
            }
            _ => panic!("unsupported timing stage"),
        };
        if let Err(error) = result {
            panic!("{}: {error}", cell.id)
        }
    }
}

#[cfg(not(feature = "panic-api"))]
impl Clock<'_> {
    pub(crate) fn core(&mut self, tr: &Trace, scale: usize) {
        for &c in Generator::cases(scale) {
            self.case::<StdMap, LocalMap>(tr, scale, c);
            self.case::<StdSet, LocalSet>(tr, scale, c);
        }
    }

    fn case<A: Table, B: Table>(&mut self, tr: &Trace, scale: usize, case: Case) {
        let cell = Cell {
            id: format!("core.{}.{case:?}.{scale}", A::KIND),
            n: tr.keys.len(),
            units: tr.keys.len(),
            seed: tr.seed,
            signature: tr.signature,
        };
        self.run(
            cell,
            || {
                assert_eq!(A::verify(tr, case), B::verify(tr, case));
                Self::time::<A>(tr, case, 1).0
            },
            |local, reps| {
                if local {
                    Self::time::<B>(tr, case, reps)
                } else {
                    Self::time::<A>(tr, case, reps)
                }
            },
        );
    }

    fn time<T: Table>(tr: &Trace, case: Case, reps: usize) -> (u64, Duration) {
        let mut digest = 0;
        let elapsed = match case {
            Case::Hit | Case::Miss | Case::Scan => {
                let table = T::build(tr, true);
                let input = if case == Case::Hit {
                    &tr.hits
                } else {
                    &tr.miss
                };
                let now = Instant::now();
                for _ in 0..reps {
                    digest = black_box(if case == Case::Scan {
                        black_box(&table).sum()
                    } else {
                        black_box(&table).queries(black_box(input))
                    });
                }
                now.elapsed()
            }
            Case::Reserve | Case::Grow => {
                let now = Instant::now();
                for _ in 0..reps {
                    digest = black_box(T::build(black_box(tr), case == Case::Reserve)).len() as u64;
                }
                now.elapsed()
            }
            Case::Repeat | Case::Churn => {
                let mut total = Duration::ZERO;
                for _ in 0..reps {
                    let mut table = T::build(tr, true);
                    let now = Instant::now();
                    digest = black_box(table.edits(black_box(tr), case));
                    total += now.elapsed();
                    black_box(&table);
                }
                total
            }
        };
        (digest, elapsed)
    }
}
