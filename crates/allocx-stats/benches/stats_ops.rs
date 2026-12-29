//! One 64-byte System allocation, one-byte write/read and exact release per unit.
//! Direct and PeakMode::Off lack exact peak accounting and are absolute baselines.
//! Only single-thread AtomicStats<_,1>(Exact) and Cell-backed Stats form a true pair.
//! A tail sample is a single operation, not a throughput batch divided by N.
mod pairs;
mod support;

use std::{
    io::{Error, Result},
    process::ExitCode,
    time::Instant,
};

use allocx_bench::{BenchConfig, Comparison, Datum, Observation, Output, Stage, Workload};
use allocx_core::{Inspect, InspectOutput, MemoryStats, Release};
use allocx_stats::{AtomicStats, PeakMode, Stats};

use pairs::{Sample, Trace};
use support::{Host, Protocol};

#[derive(Clone, Copy)]
enum Policy {
    Direct,
    Cell,
    Off,
    Exact,
}

fn local<A: Release + Inspect>(
    policy: Policy,
    domain: &A,
    trace: Trace,
    reps: usize,
) -> Result<Sample> {
    // SAFETY: Allocation and release use the very same handle.
    let span = unsafe { trace.measure(0, domain, domain, reps)? };
    let mut nodes = [None; 2];
    let mut counters = [None; 10];
    let mut out = InspectOutput::new(&mut nodes, &mut counters).expect("empty buffers");
    let report = out.capture(domain);
    let stats = out
        .nodes()
        .first()
        .copied()
        .flatten()
        .ok_or_else(|| Error::other("missing root"))?
        .stats();
    Protocol::require(
        !report.nodes_truncated() && !report.counters_truncated(),
        "short audit",
    )?;
    if matches!(policy, Policy::Direct) {
        Protocol::require(
            stats == MemoryStats::default(),
            "bare System reports counters",
        )?;
    } else {
        Sample::check_empty(stats)?;
        let peak = (!matches!(policy, Policy::Off)).then_some(Protocol::bytes());
        Protocol::require(stats.peak_live_bytes() == peak, "unexpected local peak")?;
    }
    Ok(Sample::new(
        trace.datum(span.sum),
        span.end - span.start,
        stats,
    ))
}

impl Policy {
    fn name(self) -> &'static str {
        match self {
            Self::Direct => "stats.direct",
            Self::Cell => "stats.cell",
            Self::Off => "stats.atomic.off",
            Self::Exact => "stats.atomic.exact",
        }
    }

    fn run<const AUDIT: bool>(self, trace: Trace, reps: usize) -> Result<Sample> {
        let host = Host::<AUDIT>::default();
        let result = match self {
            Self::Direct => local(self, &host, trace, reps),
            Self::Cell => local(self, &Stats::new(&host), trace, reps),
            Self::Off | Self::Exact => {
                let mode = if matches!(self, Self::Off) {
                    PeakMode::Off
                } else {
                    PeakMode::Exact
                };
                let atomic = AtomicStats::<_, 1>::try_new(&host, mode).expect("one lane");
                local(self, &atomic, trace, reps)
            }
        }?;
        Ok(result.audited(host.check(trace.total() * reps)?))
    }

    fn sample(
        self,
        config: &BenchConfig,
        out: &mut Output,
        trace: Trace,
        lane: Stage,
    ) -> Result<()> {
        let paired = matches!(self, Self::Exact) && lane == Stage::Timing;
        let work = Workload {
            id: self.name(),
            lane,
            seed: trace.seed(),
            items: trace.total() as u64,
            unit: "pair",
            setup: "one worker; 64B align16, write/read one byte, release; fresh wrapper per arm, final Inspect outside",
            allocator: "HostSystem",
            trace_digest: trace.trace_digest(),
            expected: trace.expected(),
            comparison: if paired {
                Comparison::Paired("stats.cell")
            } else {
                Comparison::Absolute
            },
        };
        match config.inputs().stage {
            Stage::Plan => out.plan(config, &work),
            Stage::Verify => {
                if paired {
                    let actual = Self::Cell.run::<true>(trace, 1)?.timed().0;
                    Protocol::require(
                        actual.digest == work.expected.digest,
                        "Cell oracle mismatch",
                    )?;
                }
                out.check(&work, self.run::<true>(trace, 1)?.timed().0)
            }
            Stage::Metrics if lane == Stage::Metrics => {
                self.run::<true>(trace, 1)?.report(out, &work, self.name())
            }
            stage if stage == lane => out.execute_timed(
                config,
                &work,
                |reps| Ok(Self::Cell.run::<false>(trace, reps)?.timed()),
                |reps| Ok(self.run::<false>(trace, reps)?.timed()),
            ),
            _ => Ok(()),
        }
    }
}

fn clock(config: &BenchConfig, out: &mut Output, seed: u64) -> Result<()> {
    let n = 256;
    let work = Workload {
        id: "stats.clock",
        lane: Stage::Metrics,
        seed,
        items: n,
        unit: "read-pair",
        setup: "median 256 back-to-back Instant deltas; not subtracted from tail",
        allocator: "none",
        trace_digest: Protocol::digest([seed, n]),
        expected: Datum {
            units_per_iter: n,
            digest: Protocol::digest([n]),
        },
        comparison: Comparison::Absolute,
    };
    match config.inputs().stage {
        Stage::Plan => out.plan(config, &work),
        Stage::Verify | Stage::Metrics => {
            let mut deltas = (0..n)
                .map(|_| Instant::now().elapsed().as_nanos())
                .collect::<Vec<_>>();
            deltas.sort_unstable();
            let units = deltas.len() as u64;
            if config.inputs().stage == Stage::Verify {
                out.check(
                    &work,
                    Datum {
                        units_per_iter: units,
                        digest: Protocol::digest([units]),
                    },
                )
            } else {
                out.observation(
                    &work,
                    "Instant",
                    Observation {
                        stage: "audit",
                        key: "clock.p50",
                        index: 0,
                        value: Some(deltas[(deltas.len() - 1) / 2]),
                        unit: "ns",
                        quality: "sampled",
                        reason: "",
                    },
                )
            }
        }
        _ => Ok(()),
    }
}

fn suite(config: &BenchConfig, out: &mut Output, items: usize, seed: u64) -> Result<()> {
    for policy in [Policy::Direct, Policy::Cell, Policy::Off, Policy::Exact] {
        for lane in [Stage::Timing, Stage::Tail, Stage::Metrics] {
            let n = if lane == Stage::Tail { 1 } else { items };
            policy.sample(config, out, Trace::new(seed, n, 1), lane)?;
        }
    }
    clock(config, out, seed)
}

fn main() -> ExitCode {
    Protocol::launch("stats_ops", "local", false, suite)
}
