//! No queue counters here. One observed call for tail, no per-call clock
//! in the throughput path, and a separate run for thread CPU observations.

use std::{
    hint::spin_loop,
    io::{Error, Result},
    sync::{
        Barrier,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc::channel,
    },
    thread::scope,
    time::{Duration, Instant},
};

use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload, pin_current_worker};

use crate::adapter::{Algorithm, Evidence, Held, TIMEOUT};

#[cfg(target_os = "linux")]
fn thread_cpu() -> Option<Duration> {
    #[repr(C)]
    struct Timespec {
        seconds: i64,
        nanos: i64,
    }

    unsafe extern "C" {
        fn clock_gettime(clock_id: i32, out: *mut Timespec) -> i32;
    }

    const CLOCK_THREAD_CPUTIME_ID: i32 = 3;

    let mut value = Timespec {
        seconds: 0,
        nanos: 0,
    };
    // SAFETY: allocx-lock exports the native locks only on audited 64-bit
    // ABIs. On Linux the matching timespec has two signed 64-bit fields.
    if unsafe { clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut value) } != 0 {
        return None;
    }
    Some(Duration::new(
        value.seconds.try_into().ok()?,
        value.nanos.try_into().ok()?,
    ))
}

#[cfg(not(target_os = "linux"))]
fn thread_cpu() -> Option<Duration> {
    None
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Operation {
    Lock(usize),
    TryFree,
    TryHeld,
}

struct Worker {
    start: Instant,
    end: Instant,
    cpu: Option<Duration>,
    overhead: Option<Duration>,
    latency: Option<Duration>,
    completed: usize,
}

struct Measurement {
    datum: Datum,
    elapsed: Duration,
    workers: Vec<Worker>,
}

struct Trial<'a, L> {
    lock: L,
    word: AtomicU64,
    cpus: &'a [usize],
    op: Operation,
    lane: Stage,
    seed: u64,
    items: usize,
}

impl<L: Algorithm> Trial<'_, L> {
    fn first(&self) -> usize {
        usize::from(self.op == Operation::TryHeld)
    }

    fn count(&self) -> usize {
        self.cpus.len() - self.first()
    }

    fn selected(&self) -> (usize, usize) {
        let worker = self.first() + self.seed as usize % self.count();
        let item = self.seed.wrapping_mul(0x9e3779b97f4a7c15) as usize % self.items;
        (worker, item)
    }

    // Each successful holder adds its one-based worker index to the
    // protected payload. Load/store, NOT fetch_add: exclusion is the lock's
    // job. Atomic storage keeps a mistaken overlap safe to diagnose.
    fn increment(&self) -> u64 {
        if self.op == Operation::TryHeld {
            return 0;
        }
        let n = self.count() as u64;
        (n * (n + 1) / 2).wrapping_mul(self.items as u64)
    }

    fn datum(&self, count: usize, word: u64) -> Datum {
        Datum {
            units_per_iter: if self.lane == Stage::Tail {
                1
            } else {
                count as u64
            },
            digest: word.rotate_left(19) ^ count as u64,
        }
    }

    fn expected(&self) -> Datum {
        self.datum(
            self.items * self.count(),
            self.seed.wrapping_add(self.increment()),
        )
    }

    fn execute<const TAIL: bool>(&self, index: usize, calls: usize) -> Result<Worker> {
        let metrics = self.lane == Stage::Metrics;
        let target = TAIL.then(|| self.selected());
        let spins = match self.op {
            Operation::Lock(n) => n,
            _ => 0,
        };
        let mut latency = None;
        let mut completed = 0;
        let cpu_start = metrics.then(thread_cpu).flatten();
        let start = Instant::now();
        for item in 0..calls {
            let read = (target == Some((index, item))).then(Instant::now);
            let guard = match self.op {
                Operation::Lock(_) => Some(Held::lock(&self.lock)),
                _ => Held::attempt(&self.lock),
            };
            if let Some(clock) = read {
                latency = Some(clock.elapsed());
            }
            if guard.is_some() == (self.op == Operation::TryHeld) {
                return Err(Error::other("try_lock result violates precondition"));
            }
            if guard.is_some() {
                let before = self.word.load(Relaxed);
                for _ in 0..spins {
                    spin_loop();
                }
                self.word
                    .store(before.wrapping_add(index as u64 + 1), Relaxed);
            }
            drop(guard);
            completed += 1;
        }
        let end = Instant::now();
        let cpu = cpu_start.and_then(|begin| thread_cpu()?.checked_sub(begin));
        let overhead = metrics.then(|| {
            let before = Instant::now();
            for _ in 0..256 {
                let _ = Instant::now().elapsed();
            }
            before.elapsed()
        });
        Ok(Worker {
            start,
            end,
            cpu,
            overhead,
            latency,
            completed,
        })
    }

    // The coordinator intentionally keeps its full allowed mask: every new
    // thread inherits this mask and verifies its own singleton before ready.
    fn launch(&self, calls: usize) -> Result<Vec<Worker>> {
        let start = Barrier::new(self.count());
        scope(|scope| {
            let (ready, waiting) = channel();
            let mut workers = Vec::new();
            let mut triggers = Vec::new();
            let mut held = None;
            let gate = &start;
            for (index, &cpu) in self.cpus.iter().enumerate() {
                let (tx, rx) = channel();
                let signal = ready.clone();
                if index < self.first() {
                    let holder = scope.spawn(move || -> Result<()> {
                        pin_current_worker(cpu)?;
                        let _owner = Held::lock(&self.lock);
                        signal.send(()).map_err(Error::other)?;
                        drop(signal);
                        // Controller dropout also releases the owner normally.
                        let _ = rx.recv();
                        Ok(())
                    });
                    held = Some((tx, holder));
                    continue;
                }
                triggers.push(tx);
                workers.push(scope.spawn(move || {
                    pin_current_worker(cpu)?;
                    signal.send(()).map_err(Error::other)?;
                    drop(signal);
                    rx.recv().map_err(Error::other)?;
                    gate.wait();
                    if self.lane == Stage::Tail {
                        self.execute::<true>(index, calls)
                    } else {
                        self.execute::<false>(index, calls)
                    }
                }));
            }
            drop(ready);
            for _ in self.cpus {
                waiting.recv_timeout(TIMEOUT).map_err(Error::other)?;
            }
            for tx in triggers {
                tx.send(()).map_err(Error::other)?;
            }
            let mut reports = Vec::new();
            for handle in workers {
                reports.push(
                    handle
                        .join()
                        .map_err(|_| Error::other("worker panicked"))??,
                );
            }
            if let Some((release, owner)) = held {
                drop(release);
                owner.join().map_err(|_| Error::other("owner panicked"))??;
            }
            Ok(reports)
        })
    }

    fn measure(&self, repeats: usize) -> Result<Measurement> {
        self.word.store(self.seed, Relaxed);
        let calls = self
            .items
            .checked_mul(repeats)
            .ok_or_else(|| Error::other("call count overflow"))?;
        let reports = self.launch(calls)?;
        let completed = reports.iter().map(|w| w.completed).sum::<usize>();
        let expected = calls
            .checked_mul(self.count())
            .ok_or_else(|| Error::other("total overflow"))?;
        let final_word = self.word.load(Relaxed);
        let increments = self.increment().wrapping_mul(repeats as u64);
        if completed != expected
            || final_word != self.seed.wrapping_add(increments)
            || Held::attempt(&self.lock).is_none()
        {
            return Err(Error::other(
                "worker count, protected word or final unlock mismatch",
            ));
        }
        let elapsed = if self.lane == Stage::Tail {
            reports
                .iter()
                .find_map(|w| w.latency)
                .ok_or_else(|| Error::other("missing acquisition"))?
        } else {
            let start = reports
                .iter()
                .map(|w| w.start)
                .min()
                .ok_or_else(|| Error::other("no workers"))?;
            let end = reports
                .iter()
                .map(|w| w.end)
                .max()
                .ok_or_else(|| Error::other("no workers"))?;
            end.duration_since(start)
        };
        let normalized = final_word.wrapping_sub(increments.wrapping_sub(self.increment()));
        Ok(Measurement {
            datum: self.datum(completed / repeats, normalized),
            elapsed,
            workers: reports,
        })
    }

    fn metrics(&self, out: &mut Output, work: &Workload<'_>) -> Result<()> {
        let workers = self.measure(1)?.workers;
        Evidence::placement::<L>(out, work, self.cpus)?;
        for (i, row) in workers.iter().enumerate() {
            let id = self.first() + i;
            let mut cpu = Evidence::observation("worker_cpu", id, 0, "ns");
            cpu.value = row.cpu.map(|t| t.as_nanos());
            if cpu.value.is_none() {
                cpu.reason = "CLOCK_THREAD_CPUTIME_ID unavailable";
            }
            out.observation(work, L::NAME, cpu)?;
            let overhead = row
                .overhead
                .ok_or_else(|| Error::other("missing clock check"))?;
            out.observation(
                work,
                L::NAME,
                Evidence::observation("clock_256_pairs", id, overhead.as_nanos(), "ns"),
            )?;
            out.observation(
                work,
                L::NAME,
                Evidence::observation("attempts", id, row.completed as u128, "calls"),
            )?;
        }
        Ok(())
    }

    fn run(&self, config: &BenchConfig, output: &mut Output, label: &str) -> Result<()> {
        let id = format!("{}.{}.v1", L::NAME, label);
        let detail = match self.lane {
            Stage::Tail => format!(
                "one acquisition or refusal at worker,item {:?}; release excluded",
                self.selected()
            ),
            Stage::Timing => {
                "wall from first worker start to last finish; includes successful release"
                    .to_string()
            }
            _ => "worker thread CPU; clock calibration outside loop".to_string(),
        };
        let setup = format!(
            "cpus={:?}; first active={}; attempts/worker={}; shared weighted increment on success; {}",
            self.cpus,
            self.first(),
            self.items,
            detail
        );
        let work = Workload {
            id: &id,
            lane: self.lane,
            seed: self.seed,
            items: self.items as u64,
            unit: if self.op == Operation::TryHeld {
                "refusal"
            } else {
                "acquisition"
            },
            setup: &setup,
            allocator: "none",
            trace_digest: Evidence::trace(&id, &setup, self.seed),
            expected: self.expected(),
            comparison: Comparison::Absolute,
        };
        match config.inputs().stage {
            Stage::Plan => output.plan(config, &work),
            Stage::Verify => output.check(&work, self.measure(1)?.datum),
            Stage::Metrics => self.metrics(output, &work),
            _ => output.execute_timed(
                config,
                &work,
                |_| Err(Error::other("no lock reference")),
                |n| self.measure(n).map(|result| (result.datum, result.elapsed)),
            ),
        }
    }
}

pub(super) struct Suite<'a> {
    config: &'a BenchConfig,
    items: usize,
}

impl<'a> Suite<'a> {
    pub(super) fn new(config: &'a BenchConfig) -> Result<Self> {
        let input = config.inputs();
        if !matches!(
            (input.part.as_str(), input.threads),
            ("solo", 1) | ("shared", 2..=64)
        ) || !matches!(
            input.stage,
            Stage::Plan | Stage::Verify | Stage::Timing | Stage::Metrics | Stage::Tail
        ) {
            return Err(Error::other(
                "native: solo requires 1 CPU, shared requires 2..=64",
            ));
        }
        let items = match (input.size.as_str(), input.items) {
            ("smoke", None) => 64,
            ("small", None) => 2048,
            ("custom", Some(n @ 1..=1_000_000)) => n,
            _ => {
                return Err(Error::other(
                    "native expects smoke, small or 1..=1000000 attempts/worker",
                ));
            }
        };
        Ok(Self { config, items })
    }

    pub(super) fn run<L: Algorithm>(&self, out: &mut Output, seed: u64) -> Result<()> {
        let input = self.config.inputs();
        let ops: &[(&str, Operation)] = if input.threads == 1 {
            &[
                ("solo", Operation::Lock(0)),
                ("try-free", Operation::TryFree),
            ]
        } else {
            &[
                ("shared-0", Operation::Lock(0)),
                ("shared-32", Operation::Lock(32)),
                ("shared-256", Operation::Lock(256)),
                ("try-held", Operation::TryHeld),
            ]
        };
        for &(label, op) in ops {
            for lane in [Stage::Timing, Stage::Tail, Stage::Metrics] {
                if !matches!(input.stage, Stage::Plan | Stage::Verify) && input.stage != lane {
                    continue;
                }
                Trial {
                    lock: L::default(),
                    word: AtomicU64::new(seed),
                    cpus: &input.cpus,
                    op,
                    lane,
                    seed,
                    items: self.items,
                }
                .run(self.config, out, label)?;
            }
        }
        Ok(())
    }
}
