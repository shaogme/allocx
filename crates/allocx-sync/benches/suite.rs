mod adapters;
mod guards;
#[cfg(feature = "inspect-ext")]
mod profile;

use std::{
    io::{Error, Result},
    sync::{Barrier, OnceLock},
    thread::{Builder, scope},
    time::{Duration, Instant},
};

use adapters::Adapters;
use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload, pin_current_worker};
use guards::Guards;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Load {
    Short,
    Long,
    Free,
    Held,
    Pair,
    Grow,
}

struct Details {
    name: &'static str,
    unit: &'static str,
    details: &'static str,
}

impl Details {
    fn new(name: &'static str, unit: &'static str, details: &'static str) -> Self {
        Self {
            name,
            unit,
            details,
        }
    }
}

impl Load {
    fn details(self) -> Details {
        match self {
            Self::Short => Details::new(
                "short",
                "guard-update-drop",
                "one shared payload, 1 add per guard",
            ),
            Self::Long => Details::new(
                "long",
                "guard-update-drop",
                "one shared payload, 64 adds per guard",
            ),
            Self::Free => Details::new(
                "try-free",
                "try-success-update-drop",
                "one private lock per worker",
            ),
            Self::Held => Details::new(
                "try-held",
                "try-failure",
                "coordinator holds shared guard throughout",
            ),
            Self::Pair => Details::new(
                "pair",
                "allocate-touch-release",
                "shared endpoint, 32 bytes, 2 calls",
            ),
            Self::Grow => Details::new(
                "grow",
                "allocate-grow-release",
                "shared endpoint, 4096 to 8192, 3 calls incl. locked copy",
            ),
        }
    }
}

/// Completed units plus an order-independent payload check. No acquisition-order
/// assertions: the two queue policies are different, and scheduling isn't fixed.
#[derive(Default)]
pub(super) struct State {
    done: u64,
    sum: u64,
}

impl State {
    fn combine(&mut self, other: Self) {
        self.done += other.done;
        self.sum += other.sum;
    }
}

pub(super) struct Job<'a> {
    work: Workload<'a>,
    stage: Stage,
    cpus: &'a [usize],
    load: Load,
    backend: &'a str,
}

impl Job<'_> {
    pub(super) fn token(seed: u64, worker: usize) -> u8 {
        // 1..=255, distinct for the supported worker counts.
        (1 + (seed % 255 + worker as u64 * 37) % 255) as u8
    }

    /// The start gate is released only after *all* spawns succeed. A failed
    /// spawn cancels before the barrier; pin failures leave via the barrier.
    /// No timeout handler ever attempts to unlink or kill a live waiter.
    fn parallel(
        &self,
        iterations: usize,
        action: impl Fn(usize, u8, usize) -> Result<State> + Sync,
    ) -> Result<(State, Duration)> {
        let count = (self.work.items as usize)
            .checked_mul(iterations)
            .ok_or_else(|| Error::other("worker count overflow"))?;
        let gate = OnceLock::<Option<Barrier>>::new();
        let ready = &gate;
        let run = &action;
        scope(|scope| {
            let mut threads = Vec::with_capacity(self.cpus.len());
            for (index, &cpu) in self.cpus.iter().enumerate() {
                let tag = Self::token(self.work.seed, index);
                let thread = Builder::new().spawn_scoped(scope, move || {
                    let pinned = pin_current_worker(cpu);
                    ready
                        .wait()
                        .as_ref()
                        .ok_or_else(|| Error::other("cancelled start"))?
                        .wait();
                    pinned?;
                    let start = Instant::now();
                    let result = run(index, tag, count)?;
                    Ok::<_, Error>(((start, Instant::now()), result))
                });
                match thread {
                    Ok(thread) => threads.push(thread),
                    Err(err) => {
                        let _ = gate.set(None);
                        return Err(err);
                    }
                }
            }
            let _ = gate.set(Some(Barrier::new(threads.len())));
            let mut span: Option<(Instant, Instant)> = None;
            let mut state = State::default();
            for thread in threads {
                let ((start, end), result) = thread
                    .join()
                    .map_err(|_| Error::other("worker panicked"))??;
                span = Some(span.map_or((start, end), |(a, b)| (a.min(start), b.max(end))));
                state.combine(result);
            }
            let (first, last) = span.ok_or_else(|| Error::other("missing worker"))?;
            Ok((state, last.duration_since(first)))
        })
    }

    fn check(&self, iterations: usize, state: State) -> Result<Datum> {
        let n = iterations as u64;
        if state.done != self.work.expected.units_per_iter * n
            || state.sum != self.work.expected.digest * n
        {
            return Err(Error::other(format!(
                "{}: wrong unit count or payload",
                self.work.id
            )));
        }
        Ok(Datum {
            units_per_iter: state.done / n,
            digest: state.sum / n,
        })
    }

    fn replay(&self, iterations: usize, out: Option<&mut Output>) -> Result<(Datum, Duration)> {
        match self.load {
            Load::Pair | Load::Grow => Adapters::run(self, iterations, out),
            _ => Guards::run(self, iterations, out),
        }
    }

    fn submit(&self, config: &BenchConfig, out: &mut Output) -> Result<()> {
        match config.inputs().stage {
            Stage::Plan => out.plan(config, &self.work),
            Stage::Verify => out.check(&self.work, self.replay(1, None)?.0),
            Stage::Timing if self.work.lane == Stage::Timing => out.execute_timed(
                config,
                &self.work,
                |_| Err(Error::other("no equivalent reference")),
                |iterations| self.replay(iterations, None),
            ),
            Stage::Metrics if self.work.lane == Stage::Metrics => {
                self.replay(1, Some(out))?;
                Ok(())
            }
            _ => Err(Error::other("unsupported wrapper lane")),
        }
    }

    pub(super) fn run(config: &BenchConfig, out: &mut Output, items: u64, seed: u64) -> Result<()> {
        let cpus = &config.inputs().cpus;
        let workers = cpus.len() as u64;
        let tags: u64 = (0..cpus.len())
            .map(|i| u64::from(Self::token(seed, i)))
            .sum();
        for (load, backends) in [
            (Load::Short, &["mutex", "fair"][..]),
            (Load::Long, &["mutex", "fair"]),
            (Load::Free, &["mutex", "fair"]),
            (Load::Held, &["mutex", "fair"]),
            (Load::Pair, &["alloc", "fair-alloc", "spin"]),
            (Load::Grow, &["alloc", "fair-alloc", "spin"]),
        ] {
            let Details {
                name,
                unit,
                details,
            } = load.details();
            let setup = format!(
                "{workers} workers x {items}, {details}; contiguous repeats, first start to last finish, no setup/join/checks"
            );
            let trace = (0..cpus.len()).fold(seed ^ items.rotate_left(17) ^ load as u64, |h, i| {
                h.rotate_left(9).wrapping_mul(1099511628211) ^ u64::from(Self::token(seed, i))
            });
            for &backend in backends {
                let id = format!("sync.{backend}.{name}.v1");
                let domain = match load {
                    Load::Pair | Load::Grow => "HostSystem; copy resize",
                    _ => "guarded state",
                };
                let work = Workload {
                    id: &id,
                    seed,
                    items,
                    unit,
                    setup: &setup,
                    allocator: domain,
                    lane: if cfg!(feature = "inspect-ext") {
                        Stage::Metrics
                    } else {
                        Stage::Timing
                    },
                    trace_digest: trace,
                    expected: Datum {
                        units_per_iter: items * workers,
                        digest: items * tags * if load == Load::Long { 64 } else { 1 },
                    },
                    comparison: Comparison::Absolute,
                };
                Job {
                    work,
                    stage: config.inputs().stage,
                    cpus,
                    load,
                    backend,
                }
                .submit(config, out)?;
            }
        }
        Ok(())
    }
}
