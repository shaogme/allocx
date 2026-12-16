//! Untimed candidate-only observations, including a refused allocation followed
//! by a successful retry on the same Cow. Charge only exact requests made by
//! the payload, never the source, trace, process heap, padding or RSS.

use std::{
    io::{Error, Result},
    num::NonZeroUsize,
};

use allocx_bench::{HostSystem, Observation, Output, Workload};
use allocx_core::AllocError;
use allocx_testkit::{FaultInjectingAllocator, TraceEvent, TracingAllocator};

use super::require;

pub(super) type Audit = TracingAllocator<FaultInjectingAllocator<HostSystem>>;

#[derive(Default)]
pub(super) struct Counts {
    acquired: u64,
    refused: u64,
    released: u64,
    live: u64,
    peak: u64,
}

impl Counts {
    pub(super) fn trace(fail: Option<NonZeroUsize>) -> Result<Audit> {
        Audit::new(FaultInjectingAllocator::new(HostSystem, fail), 8).map_err(Error::other)
    }

    pub(super) fn live(&self) -> u64 {
        self.live
    }

    pub(super) fn read(trace: &Audit, size: usize) -> Result<Self> {
        let snapshot = trace.try_snapshot().map_err(Error::other)?;
        require(!snapshot.overflowed, "Cow trace overflow")?;
        let mut counts = Self::default();
        for event in snapshot.events {
            let request = match event {
                TraceEvent::Allocate {
                    request, result, ..
                } => {
                    if let Err(error) = result {
                        require(error == AllocError::exhausted(), "unexpected error")?;
                        counts.refused += 1;
                    } else {
                        counts.acquired += 1;
                        counts.live += request.layout().size() as u64;
                    }
                    request
                }
                TraceEvent::Release { request, .. } => {
                    counts.released += 1;
                    counts.live = counts
                        .live
                        .checked_sub(request.layout().size() as u64)
                        .ok_or_else(|| Error::other("unmatched release"))?;
                    request
                }
                _ => return Err(Error::other("unexpected growth during Cow transition")),
            };
            require(
                request.layout().size() == size && request.layout().align() == 1,
                "unexpected Cow payload layout",
            )?;
            counts.peak = counts.peak.max(counts.live);
        }
        Ok(counts)
    }

    pub(super) fn check(&self, acquired: u64, refused: u64, released: u64) -> Result<()> {
        require(
            self.acquired == acquired && self.refused == refused && self.released == released,
            "unexpected allocation, rejection or release count",
        )
    }

    pub(super) fn emit(&self, out: &mut Output, work: &Workload<'_>, stage: &str) -> Result<()> {
        let mut metric = |key, value: u64, unit| {
            out.observation(
                work,
                "candidate",
                Observation {
                    stage,
                    key,
                    index: 0,
                    value: Some(value.into()),
                    unit,
                    quality: "exact",
                    reason: "",
                },
            )
        };
        metric("allocate_total", self.acquired, "call")?;
        metric("release_total", self.released, "call")?;
        metric("live_requested", self.live, "byte")?;
        metric("peak_requested_so_far", self.peak, "byte")
    }
}
