//! Absolute costs of resetting caller-owned buffers and capturing Inspect.
//! The complete and fast selections report the same cheap atomic snapshot;
//! neither is a deep scan. Saturation is an unclocked synthetic child meter,
//! not a claim to have overflowed Stats' private counters.
mod support;

use std::{
    alloc::Layout,
    hint::black_box,
    io::{Error, Result},
    process::ExitCode,
    time::{Duration, Instant},
};

use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload};
use allocx_core::{
    AllocRequest, BlockGuard, Inspect, InspectCounter, InspectNode, InspectOutput, InspectReport,
    MemoryStats, MemoryStatsParts, Release,
    diagnostics::{
        AtomicEvent, Coverage, Diagnostic, DiagnosticReport, DiagnosticRequest, Reading, Window,
    },
};
use allocx_stats::{AtomicStats, PeakMode, Stats, diag::SNAPSHOT};

use support::{Host, Protocol};

#[derive(Clone, Copy)]
enum Case {
    Direct,
    Cell,
    ShortNodes,
    ShortCounters,
    ShortBoth,
    Atomic,
    Fast,
    Selected,
    ShortDetail,
}

#[derive(Default)]
struct Buffers {
    nodes: [Option<InspectNode>; 2],
    counters: [Option<InspectCounter>; 10],
    details: [Option<Diagnostic>; 1],
}

#[derive(Clone, Copy, Default)]
struct Reports {
    tree: InspectReport,
    detail: Option<DiagnosticReport>,
}

impl Reports {
    fn datum(self, n: usize) -> Datum {
        let sidecar = self.detail.unwrap_or_default();
        Datum {
            units_per_iter: n as u64,
            digest: Protocol::digest([
                self.tree.nodes_written() as u64,
                self.tree.counters_written() as u64,
                self.tree.nodes_truncated() as u64,
                self.tree.counters_truncated() as u64,
                sidecar.written as u64,
                sidecar.truncated as u64,
            ]),
        }
    }

    fn report(self, out: &mut Output, work: &Workload<'_>) -> Result<()> {
        let record = |key, value, unit| (key, (value, unit));
        let detail = self.detail;
        let rows = [
            record("nodes.written", Some(self.tree.nodes_written()), "nodes"),
            record(
                "nodes.truncated",
                Some(self.tree.nodes_truncated() as usize),
                "flag",
            ),
            record(
                "counters.written",
                Some(self.tree.counters_written()),
                "counters",
            ),
            record(
                "counters.truncated",
                Some(self.tree.counters_truncated() as usize),
                "flag",
            ),
            record("details.written", detail.map(|r| r.written), "readings"),
            record(
                "details.truncated",
                detail.map(|r| r.truncated as usize),
                "flag",
            ),
            record("scan.used", detail.map(|r| r.scan_used), "units"),
        ];
        for (key, (value, unit)) in rows {
            Protocol::emit(out, work, "Inspect", (key, unit), value)?;
        }
        Ok(())
    }
}

impl Case {
    fn name(self) -> &'static str {
        match self {
            Self::Direct => "stats.inspect.direct",
            Self::Cell => "stats.inspect.cell",
            Self::ShortNodes => "stats.inspect.short-nodes",
            Self::ShortCounters => "stats.inspect.short-counters",
            Self::ShortBoth => "stats.inspect.short-both",
            Self::Atomic => "stats.inspect.atomic",
            Self::Fast => "stats.inspect.fast",
            Self::Selected => "stats.inspect.selected",
            Self::ShortDetail => "stats.inspect.short-detail",
        }
    }

    fn nodes(self) -> usize {
        if matches!(self, Self::ShortNodes | Self::ShortBoth) {
            1
        } else {
            2
        }
    }

    fn counters(self) -> usize {
        if matches!(self, Self::ShortCounters | Self::ShortBoth) {
            1
        } else {
            10
        }
    }

    fn details(self) -> Option<usize> {
        match self {
            Self::Fast | Self::Selected => Some(1),
            Self::ShortDetail => Some(0),
            _ => None,
        }
    }

    fn work(self, seed: u64, n: usize, lane: Stage, setup: &str) -> Workload<'_> {
        let direct = matches!(self, Self::Direct);
        let expected = [
            if direct { 1 } else { self.nodes() as u64 },
            if direct { 0 } else { self.counters() as u64 },
            u64::from(matches!(self, Self::ShortNodes | Self::ShortBoth)),
            u64::from(matches!(self, Self::ShortCounters | Self::ShortBoth)),
            u64::from(matches!(self, Self::Fast | Self::Selected)),
            u64::from(matches!(self, Self::ShortDetail)),
        ];
        Workload {
            id: self.name(),
            seed,
            lane,
            items: n as u64,
            unit: "capture",
            setup,
            allocator: "HostSystem",
            trace_digest: Protocol::digest(self.name().bytes().map(u64::from).chain([
                seed,
                n as u64,
                Protocol::bytes() as u64,
            ])),
            expected: Datum {
                units_per_iter: n as u64,
                digest: Protocol::digest(expected),
            },
            comparison: Comparison::Absolute,
        }
    }

    fn capture(self, allocator: &impl Inspect, buffers: &mut Buffers) -> Reports {
        let nodes = &mut buffers.nodes[..self.nodes()];
        let counters = &mut buffers.counters[..self.counters()];
        nodes.fill(None);
        counters.fill(None);
        let selected = [SNAPSHOT];
        let mut output = if let Some(capacity) = self.details() {
            let detail = &mut buffers.details[..capacity];
            detail.fill(None);
            let request = if matches!(self, Self::Fast) {
                DiagnosticRequest::cheap()
            } else {
                DiagnosticRequest::selected(&selected).with_scan_budget(1024)
            };
            InspectOutput::with_diagnostics(nodes, counters, detail, request)
                .expect("valid selection")
        } else {
            InspectOutput::new(nodes, counters).expect("cleared buffers")
        };
        let tree = if matches!(self, Self::Fast) {
            output.fast_only().capture(black_box(allocator))
        } else {
            output.capture(black_box(allocator))
        };
        black_box(&output);
        Reports {
            tree,
            detail: output.diagnostic_report(),
        }
    }

    fn validate(self, buffers: &Buffers, reports: Reports, failures: usize) -> Result<()> {
        let root = buffers.nodes[0].ok_or_else(|| Error::other("root omitted"))?;
        Protocol::require(root.parent().is_none(), "unexpected parent")?;
        if matches!(self, Self::Direct) {
            return Protocol::require(
                root.component() == "bench::System" && root.stats() == MemoryStats::default(),
                "bare root",
            );
        }
        let component = if matches!(
            self,
            Self::Atomic | Self::Fast | Self::Selected | Self::ShortDetail
        ) {
            "allocx-stats::AtomicStats"
        } else {
            "allocx-stats::Stats"
        };
        let expected = MemoryStats::from_parts(MemoryStatsParts {
            live_requested_bytes: Some(Protocol::bytes()),
            live_blocks: Some(1),
            peak_live_bytes: Some(Protocol::bytes()),
            failed_requests: Some(failures),
            ..MemoryStatsParts::default()
        });
        Protocol::require(
            root.component() == component && root.stats() == expected,
            "incorrect live root",
        )?;
        if self.nodes() == 2 {
            let child = buffers.nodes[1].ok_or_else(|| Error::other("child omitted"))?;
            Protocol::require(
                child.component() == "bench::System"
                    && child.parent().is_some_and(|i| i.as_usize() == 0),
                "incorrect child",
            )?;
        }
        for slot in &buffers.counters[..self.counters()] {
            let count = slot.ok_or_else(|| Error::other("incomplete counter prefix"))?;
            let expected = match count.name() {
                "allocx-stats::failed_exhausted" | "allocx-stats::failed_quota_exceeded" => {
                    failures
                }
                _ => 0,
            };
            Protocol::require(
                count.node().as_usize() == 0 && count.value() == expected && !count.saturated(),
                "incorrect failure counter",
            )?;
        }
        let total = buffers
            .counters
            .iter()
            .flatten()
            .map(|v| v.value())
            .sum::<usize>();
        Protocol::require(
            total
                == if self.counters() == 10 {
                    2 * failures
                } else {
                    0
                },
            "error categories missing or double counted",
        )?;
        if let Some(capacity) = self.details() {
            let detail = reports
                .detail
                .ok_or_else(|| Error::other("detail missing"))?;
            Protocol::require(
                detail.scan_used == 0 && detail.scan_denied == 0 && !detail.any_saturated,
                "unexpected scan",
            )?;
            if capacity == 1 {
                let row = buffers.details[0].ok_or_else(|| Error::other("missing reading"))?;
                Protocol::require(
                    row.def == &SNAPSHOT
                        && row.node.as_usize() == 0
                        && row.value == Reading::Exact(1)
                        && row.window == Window::Node
                        && row.coverage == Coverage::Whole,
                    "incorrect snapshot status",
                )?;
            }
        }
        Ok(())
    }

    fn measure<A: Release + Inspect>(
        self,
        allocator: &A,
        n: usize,
        reps: usize,
        failures: usize,
    ) -> Result<(Reports, Duration)> {
        let rejected = AllocRequest::try_new(Layout::new::<u8>()).expect("nonzero");
        for _ in 0..failures {
            Protocol::require(
                BlockGuard::try_new(allocator, rejected).is_err(),
                "reject fixture",
            )?;
        }
        let block = BlockGuard::try_new(allocator, Protocol::request()).map_err(Error::other)?;
        let mut buffers = Buffers::default();
        let mut reports = Reports::default();
        let start = Instant::now();
        for _ in 0..reps {
            for _ in 0..n {
                reports = black_box(self.capture(allocator, &mut buffers));
            }
        }
        let elapsed = start.elapsed();
        self.validate(&buffers, reports, failures)?;
        drop(block);
        if !matches!(self, Self::Direct) {
            self.capture(allocator, &mut buffers);
            Protocol::require(
                buffers.nodes[0].is_some_and(|r| {
                    r.stats().live_blocks() == Some(0)
                        && r.stats().live_requested_bytes() == Some(0)
                }),
                "fixture not released",
            )?;
        }
        Ok((reports, elapsed))
    }

    fn run(self, n: usize, reps: usize, failures: usize) -> Result<(Reports, Duration)> {
        let host = Host::<true, true>::default();
        let sample = match self {
            Self::Direct => self.measure(&host, n, reps, failures),
            Self::Atomic | Self::Fast | Self::Selected | Self::ShortDetail => {
                let stats = AtomicStats::<_, 1>::try_new(&host, PeakMode::Exact).expect("one lane");
                self.measure(&stats, n, reps, failures)
            }
            _ => self.measure(&Stats::new(&host), n, reps, failures),
        }?;
        host.check(1)?;
        Ok(sample)
    }
}

// Stats' private overflows are tested in its unit tests. Here we probe the public
// Inspect transport using an independent child with a real saturating meter.
fn saturation(config: &BenchConfig, out: &mut Output, seed: u64) -> Result<()> {
    let work = Workload {
        id: "stats.inspect.saturation",
        lane: Stage::Metrics,
        seed,
        items: 2,
        unit: "reading",
        setup: "synthetic child: MAX exact then +1; unclocked",
        allocator: "Stats over HostSystem",
        trace_digest: Protocol::digest([seed, usize::MAX as u64, 1]),
        expected: Datum {
            units_per_iter: 2,
            digest: Protocol::digest([0, 1]),
        },
        comparison: Comparison::Absolute,
    };
    match config.inputs().stage {
        Stage::Plan => return out.plan(config, &work),
        Stage::Verify | Stage::Metrics => {}
        _ => return Ok(()),
    }
    let meter = AtomicEvent::empty();
    let mut flags = [0; 2];
    for (i, delta) in [usize::MAX, 1].into_iter().enumerate() {
        meter.add(delta);
        let reading = meter.read();
        let overflow = reading == Reading::Saturated;
        Protocol::require(
            overflow || reading == Reading::Exact(usize::MAX),
            "unexpected reading",
        )?;
        let mut nodes = [None; 3];
        let mut counters = [None; 11];
        let mut output = InspectOutput::new(&mut nodes, &mut counters).expect("empty");
        let stats = Stats::new(Host::<false>::default());
        output.capture(&stats);
        let root = output
            .counter(0)
            .ok_or_else(|| Error::other("missing parent"))?
            .node();
        let child = output
            .push_node(
                "bench::synthetic",
                None,
                Some(root),
                MemoryStats::from_parts(MemoryStatsParts {
                    counters_saturated: overflow,
                    ..MemoryStatsParts::default()
                }),
            )
            .ok_or_else(|| Error::other("missing meter"))?;
        output.push_counter(child, "bench::events", usize::MAX, overflow);
        let row = output
            .counter(10)
            .ok_or_else(|| Error::other("missing counter"))?;
        Protocol::require(
            row.value() == usize::MAX
                && row.saturated() == overflow
                && output
                    .node(child)
                    .is_some_and(|node| node.stats().counters_saturated() == overflow)
                && output.nodes()[0].is_some_and(|node| !node.stats().counters_saturated()),
            "saturation leaked across nodes",
        )?;
        flags[i] = u64::from(row.saturated());
    }
    Protocol::require(flags == [0, 1], "MAX is exact; MAX+1 saturates")?;
    if config.inputs().stage == Stage::Verify {
        out.check(
            &work,
            Datum {
                units_per_iter: 2,
                digest: Protocol::digest(flags),
            },
        )
    } else {
        Protocol::emit(
            out,
            &work,
            "AtomicEvent",
            ("max.saturated", "flag"),
            Some(flags[0] as usize),
        )?;
        Protocol::emit(
            out,
            &work,
            "AtomicEvent",
            ("overflow.saturated", "flag"),
            Some(flags[1] as usize),
        )
    }
}

fn suite(config: &BenchConfig, out: &mut Output, items: usize, seed: u64) -> Result<()> {
    for case in [
        Case::Direct,
        Case::Cell,
        Case::ShortNodes,
        Case::ShortCounters,
        Case::ShortBoth,
        Case::Atomic,
        Case::Fast,
        Case::Selected,
        Case::ShortDetail,
    ] {
        let failures = 1 + (seed % 4) as usize;
        let setup = format!(
            "{failures} injected refusals + one live 64B block, reset + capture: nodes={}, counters={}, details={:?}; check/release outside",
            case.nodes(),
            case.counters(),
            case.details()
        );
        for lane in [Stage::Timing, Stage::Metrics] {
            let work = case.work(seed, items, lane, &setup);
            match config.inputs().stage {
                Stage::Plan => out.plan(config, &work)?,
                Stage::Verify => out.check(&work, case.run(items, 1, failures)?.0.datum(items))?,
                Stage::Timing if lane == Stage::Timing => out.execute_timed(
                    config,
                    &work,
                    |_| Err(Error::other("unpaired")),
                    |reps| {
                        let (report, elapsed) = case.run(items, reps, failures)?;
                        Ok((report.datum(items), elapsed))
                    },
                )?,
                Stage::Metrics if lane == Stage::Metrics => {
                    case.run(items, 1, failures)?.0.report(out, &work)?
                }
                _ => {}
            }
        }
    }
    saturation(config, out, seed)
}

fn main() -> ExitCode {
    Protocol::launch("stats_inspect", "inspect", false, suite)
}
