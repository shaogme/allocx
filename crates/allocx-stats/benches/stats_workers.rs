//! Same fixed record array and peak policy on both arms; only lane routing differs.
//! A unit is one allocate/release pair. --items is per worker. No cross-thread
//! pointer transfer: cross-lane changes the release handle on the calling thread.
mod pairs;
mod support;

use std::{
    io::{Error, Result},
    process::ExitCode,
    sync::{RwLock, mpsc::channel},
    thread::{Builder, scope},
};

use allocx_bench::{BenchConfig, Comparison, Output, Stage, Workload, pin_current_worker};
use allocx_core::{BlockGuard, Release};
use allocx_stats::{AtomicStats, PeakMode};

use pairs::{Sample, Span, Trace};
use support::{Host, Protocol};

const LANES: usize = 64;

#[derive(Clone, Copy)]
enum Route {
    Shared,
    Striped,
    Cross,
}

impl Route {
    fn indices(self, worker: usize, threads: usize) -> (usize, usize) {
        match self {
            Self::Shared => (0, 0),
            Self::Striped => (worker, worker),
            Self::Cross => (worker, (worker + 1) % threads.max(2)),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Striped => "striped",
            Self::Cross => "cross-lane",
        }
    }
}

struct Team<'a> {
    trace: Trace,
    cpus: &'a [usize],
    mode: PeakMode,
}

impl Team<'_> {
    fn intervals<A: Release + Sync>(
        &self,
        stats: &AtomicStats<A, LANES>,
        route: Route,
        reps: usize,
    ) -> Result<Vec<Span>> {
        let ready = RwLock::new(());
        scope(|scope| {
            let gate = ready.write().expect("new lock");
            let (arrived, wait) = channel();
            let mut handles = Vec::new();
            for (worker, &cpu) in self.cpus.iter().enumerate() {
                let (from, to) = route.indices(worker, self.cpus.len());
                let allocate = stats.lane(from).expect("validated worker");
                let release = stats.lane(to).expect("validated worker");
                let signal = arrived.clone();
                let latch = &ready;
                handles.push(Builder::new().spawn_scoped(scope, move || {
                    let pinned = pin_current_worker(cpu);
                    signal.send(()).map_err(Error::other)?;
                    drop(latch.read().expect("coordinator owns only write guard"));
                    pinned?;
                    // SAFETY: Both handles borrow this same AtomicStats and inner instance.
                    unsafe { self.trace.measure(worker, &allocate, &release, reps) }
                })?);
            }
            // No thread creation, affinity work, queue wait or join in the measured
            // interval. Dropping the writer on early error also lets everyone exit.
            drop(arrived);
            for _ in self.cpus {
                wait.recv().map_err(Error::other)?;
            }
            drop(gate);
            handles
                .into_iter()
                .map(|h| h.join().map_err(|_| Error::other("worker panicked"))?)
                .collect()
        })
    }

    fn sample<const AUDIT: bool>(&self, route: Route, reps: usize) -> Result<Sample> {
        let host = Host::<AUDIT>::default();
        let mut stats = AtomicStats::<_, LANES>::try_new(&host, self.mode).expect("nonzero lanes");
        let spans = self.intervals(&stats, route, reps)?;
        let first = spans
            .iter()
            .map(|span| span.start)
            .min()
            .ok_or_else(|| Error::other("no workers"))?;
        let last = spans
            .iter()
            .map(|span| span.end)
            .max()
            .ok_or_else(|| Error::other("no workers"))?;
        let sum = spans.iter().map(|span| span.sum).sum();
        let upstream = host.check(self.trace.total() * reps)?;
        let snapshot = stats
            .try_snapshot()
            .map_err(|_| Error::other("unavailable after join"))?;
        Protocol::require(
            snapshot == stats.snapshot_mut(),
            "shared vs exclusive snapshot mismatch",
        )?;
        let counts = snapshot.stats();
        Sample::check_empty(counts)?;
        Protocol::require(
            match self.mode {
                PeakMode::Off => counts.peak_live_bytes().is_none(),
                PeakMode::Exact => counts.peak_live_bytes().is_some_and(|p| {
                    p.is_multiple_of(Protocol::bytes())
                        && (Protocol::bytes()..=Protocol::bytes() * self.cpus.len()).contains(&p)
                }),
            },
            "atomic peak outside logical live bound",
        )?;
        Ok(Sample::new(self.trace.datum(sum), last - first, counts).audited(upstream))
    }

    // A final zero alone cannot distinguish correct accounting from no updates.
    // Hold a full wave, then observe the quiescent sum after each release. The
    // cross-lane path may leave nonzero individual lane residues even at zero.
    fn verify_live(&self, route: Route) -> Result<()> {
        let host = Host::<true>::default();
        let stats = AtomicStats::<_, LANES>::try_new(&host, self.mode).expect("nonzero lanes");
        let n = self.cpus.len();
        let lanes = (0..n)
            .map(|i| {
                let (from, to) = route.indices(i, n);
                (
                    stats.lane(from).expect("source"),
                    stats.lane(to).expect("destination"),
                )
            })
            .collect::<Vec<_>>();
        let mut blocks = lanes
            .iter()
            .map(|(from, _)| BlockGuard::try_new(from, Protocol::request()).map_err(Error::other))
            .collect::<Result<Vec<_>>>()?;
        for remaining in (0..=n).rev() {
            let snapshot = stats
                .try_snapshot()
                .map_err(|_| Error::other("quiescent snapshot"))?;
            let counts = snapshot.stats();
            Protocol::require(
                counts.live_requested_bytes() == Some(remaining * Protocol::bytes())
                    && counts.live_blocks() == Some(remaining)
                    && counts.peak_live_bytes()
                        == (self.mode == PeakMode::Exact).then_some(n * Protocol::bytes())
                    && counts.failed_requests() == Some(0)
                    && !counts.counters_saturated(),
                "live-wave imbalance",
            )?;
            if let Some(block) = blocks.pop() {
                let (_, ptr) = block.into_raw_parts();
                // SAFETY: This is the paired release handle of the same AtomicStats,
                // and the popped guard gives unique ownership and the exact request.
                unsafe { lanes[blocks.len()].1.release(ptr) };
            }
        }
        host.check(n)?;
        Ok(())
    }

    fn run(
        &self,
        config: &BenchConfig,
        out: &mut Output,
        id: &str,
        candidate: Route,
    ) -> Result<()> {
        let reference = match candidate {
            Route::Cross => Route::Striped,
            _ => Route::Shared,
        };
        if config.inputs().stage == Stage::Verify {
            self.verify_live(reference)?;
            self.verify_live(candidate)?;
        }
        let setup = format!(
            "{} workers x {} pairs of 64B align16, write/read one byte; 64 lanes, peak={:?}; {} vs {}; first worker start to last finish, no spawn/join",
            self.cpus.len(),
            self.trace.total() / self.cpus.len(),
            self.mode,
            candidate.name(),
            reference.name()
        );
        for lane in [Stage::Timing, Stage::Metrics] {
            let work = Workload {
                id,
                lane,
                seed: self.trace.seed(),
                items: self.trace.total() as u64,
                unit: "pair",
                setup: &setup,
                allocator: "HostSystem",
                trace_digest: self.trace.trace_digest(),
                expected: self.trace.expected(),
                comparison: Comparison::Paired(reference.name()),
            };
            match config.inputs().stage {
                Stage::Plan => out.plan(config, &work)?,
                Stage::Verify => {
                    let control = self.sample::<true>(reference, 1)?.timed().0;
                    Protocol::require(
                        control.digest == work.expected.digest,
                        "reference checksum mismatch",
                    )?;
                    out.check(&work, self.sample::<true>(candidate, 1)?.timed().0)?;
                }
                Stage::Timing if lane == Stage::Timing => out.execute_timed(
                    config,
                    &work,
                    |reps| Ok(self.sample::<false>(reference, reps)?.timed()),
                    |reps| Ok(self.sample::<false>(candidate, reps)?.timed()),
                )?,
                Stage::Metrics if lane == Stage::Metrics => {
                    for route in [candidate, reference] {
                        let run = self.sample::<true>(route, 1)?;
                        run.report(out, &work, route.name())?;
                        Protocol::emit(
                            out,
                            &work,
                            route.name(),
                            ("workers", "threads"),
                            Some(self.cpus.len()),
                        )?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn suite(config: &BenchConfig, out: &mut Output, items: usize, seed: u64) -> Result<()> {
    let cpus = &config.inputs().cpus;
    Protocol::require(cpus.len() <= LANES, "expected 1..=64 worker CPUs")?;
    let trace = Trace::new(seed, items, cpus.len());
    let mut team = Team {
        trace,
        cpus,
        mode: PeakMode::Off,
    };
    team.run(config, out, "stats.striped.off", Route::Striped)?;
    team.run(config, out, "stats.cross-lane.off", Route::Cross)?;
    team.mode = PeakMode::Exact;
    team.run(config, out, "stats.striped.exact", Route::Striped)
}

fn main() -> ExitCode {
    Protocol::launch("stats_workers", "concurrent", true, suite)
}
