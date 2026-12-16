//! Untimed collection-boundary accounting. Counts calls, not the nested calls
//! inside Core's default resize; peak is taken at API boundaries only.

use std::io::{Error, Result};

use allocx_bench::{BenchConfig, Comparison, Datum, Failure, Observation, Output, Stage, Workload};
use allocx_testkit::{TraceEvent, TracingAllocator};

use super::require;

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(super) struct Counts {
    allocations: u64,
    acquired: u64,
    releases: u64,
    resizes: u64,
    mappings: u64,
    rejected: u64,
    live: u64,
    peak: u64,
}

impl Counts {
    pub(super) fn read<A>(trace: &TracingAllocator<A>) -> Result<Self> {
        let snapshot = trace.try_snapshot().map_err(Error::other)?;
        require(!snapshot.overflowed, "trace overflow")?;
        let mut counts = Self::default();
        for event in snapshot.events {
            match event {
                TraceEvent::Allocate {
                    request, result, ..
                } => {
                    counts.allocations += 1;
                    if result.is_ok() {
                        counts.acquired += 1;
                        counts.live += request.layout().size() as u64;
                    } else {
                        counts.rejected += 1;
                    }
                }
                TraceEvent::Release { request, .. } => {
                    counts.releases += 1;
                    counts.remove(request.layout().size())?;
                }
                TraceEvent::Resize {
                    old,
                    new,
                    result,
                    range_count,
                    ..
                } => {
                    counts.resizes += 1;
                    counts.mappings += range_count as u64;
                    if result.is_ok() {
                        counts.remove(old.layout().size())?;
                        counts.live += new.layout().size() as u64;
                    } else {
                        counts.rejected += 1;
                    }
                }
                _ => return Err(Error::other("unexpected allocator operation")),
            }
            counts.peak = counts.peak.max(counts.live);
        }
        Ok(counts)
    }

    fn remove(&mut self, bytes: usize) -> Result<()> {
        self.live = self
            .live
            .checked_sub(bytes as u64)
            .ok_or_else(|| Error::other("release underflow"))?;
        Ok(())
    }

    pub(super) fn live(self) -> u64 {
        self.live
    }

    pub(super) fn verify_drop(self, refusals: u64) -> Result<()> {
        require(
            self.rejected == refusals && self.live == 0 && self.acquired == self.releases,
            "failure count or release mismatch",
        )
    }

    pub(super) fn verify_nodes(self, nodes: usize) -> Result<()> {
        require(
            self.allocations == nodes as u64 && self.resizes == 0,
            "node allocation mismatch",
        )
    }

    pub(super) fn verify_growth(self) -> Result<()> {
        require(
            self.allocations == 1 && self.resizes == 1 && self.mappings == 2,
            "wrapped growth did not resize two ranges",
        )
    }

    fn emit(
        self,
        before: Self,
        output: &mut Output,
        spec: &Workload<'_>,
        phase: &str,
    ) -> Result<()> {
        let mut emit = |key: &str, value: u64, unit: &str| {
            output.observation(
                spec,
                "candidate",
                Observation {
                    stage: phase,
                    key,
                    index: 0,
                    value: Some(value.into()),
                    unit,
                    quality: "exact",
                    reason: "",
                },
            )
        };
        emit(
            "allocate_calls",
            self.allocations - before.allocations,
            "call",
        )?;
        emit("resize_calls", self.resizes - before.resizes, "call")?;
        emit("resize_ranges", self.mappings - before.mappings, "range")?;
        emit("release_calls", self.releases - before.releases, "call")?;
        emit("live_requested", self.live, "byte")?;
        emit("boundary_peak_so_far", self.peak, "byte")
    }
}

pub(super) struct Audit {
    before: Counts,
    after: Counts,
    dropped: Counts,
    result: Datum,
}

impl Audit {
    pub(super) fn new(before: Counts, after: Counts, dropped: Counts, result: Datum) -> Self {
        Self {
            before,
            after,
            dropped,
            result,
        }
    }

    pub(super) fn space(
        config: &BenchConfig,
        output: &mut Output,
        work: &Workload<'_>,
        inspect: impl FnOnce() -> Result<Audit>,
    ) -> Result<()> {
        let spec = Workload {
            lane: Stage::Space,
            comparison: Comparison::Absolute,
            ..*work
        };
        match config.inputs().stage {
            Stage::Plan => output.plan(config, &spec),
            stage @ (Stage::Verify | Stage::Space) => {
                let audit = inspect()?;
                audit.dropped.verify_drop(0)?;
                require(
                    audit.result.units_per_iter == spec.expected.units_per_iter
                        && audit.result.digest == spec.expected.digest,
                    "space result differs from planned trajectory",
                )?;
                if stage == Stage::Verify {
                    return output.check(&spec, audit.result);
                }
                audit
                    .before
                    .emit(Counts::default(), output, &spec, "prepare")?;
                audit.after.emit(audit.before, output, &spec, "operation")?;
                audit.dropped.emit(audit.after, output, &spec, "drop")
            }
            _ => Ok(()),
        }
    }

    pub(super) fn failure(
        config: &BenchConfig,
        output: &mut Output,
        mut spec: Workload<'_>,
        inspect: impl FnOnce() -> Result<Failure<'static>>,
    ) -> Result<()> {
        spec.lane = Stage::Failure;
        match config.inputs().stage {
            Stage::Plan => output.plan(config, &spec),
            stage @ (Stage::Verify | Stage::Failure) => {
                let row = inspect()?;
                require(
                    row.live_before == row.live_after && row.digest == spec.expected.digest,
                    "failure changed state",
                )?;
                if stage == Stage::Verify {
                    output.check(
                        &spec,
                        Datum {
                            units_per_iter: 1,
                            digest: row.digest,
                        },
                    )
                } else {
                    output.failure(&spec, row)
                }
            }
            _ => Ok(()),
        }
    }
}
