//! Pair trajectories. No per-operation sample, snapshot or counter instrumentation
//! in the throughput path. A byte round-trip makes the result observable.
use std::{
    hint::black_box,
    io::{Error, Result},
    time::{Duration, Instant},
};

use allocx_bench::{Datum, Output, Workload};
use allocx_core::{AllocRequest, MemoryStats, Release};

use crate::support::Protocol;

pub struct Span {
    pub start: Instant,
    pub end: Instant,
    pub sum: u64,
}

#[derive(Clone, Copy)]
pub struct Trace {
    seed: u64,
    items: usize,
    workers: usize,
}

impl Trace {
    pub fn new(seed: u64, items: usize, workers: usize) -> Self {
        Self {
            seed,
            items,
            workers,
        }
    }

    pub fn seed(self) -> u64 {
        self.seed
    }

    fn byte(self, worker: usize) -> u8 {
        ((self.seed.rotate_left(17) ^ worker as u64) % 251 + 1) as u8
    }

    pub fn total(self) -> usize {
        self.items * self.workers
    }

    pub fn trace_digest(self) -> u64 {
        Protocol::digest(
            [
                self.seed,
                Protocol::bytes() as u64,
                16,
                self.items as u64,
                self.workers as u64,
            ]
            .into_iter()
            .chain((0..self.workers).map(|i| u64::from(self.byte(i)))),
        )
    }

    pub fn expected(self) -> Datum {
        let sum = (0..self.workers)
            .map(|i| u64::from(self.byte(i)) * self.items as u64)
            .sum();
        self.datum(sum)
    }

    pub fn datum(self, sum: u64) -> Datum {
        Datum {
            units_per_iter: self.total() as u64,
            digest: Protocol::digest([self.total() as u64, sum]),
        }
    }

    /// # Safety
    /// Allocate and release must belong to the same accounting and release domain.
    pub unsafe fn measure<A: Release>(
        self,
        worker: usize,
        allocate: &A,
        release: &A,
        reps: usize,
    ) -> Result<Span> {
        let req = Protocol::request();
        let byte = self.byte(worker);
        let mut sum = 0;
        let start = Instant::now();
        for _ in 0..reps {
            for _ in 0..self.items {
                // SAFETY: Caller guarantees handles from the same instance, either
                // identical or lanes of one AtomicStats. No pointers escape.
                sum += u64::from(unsafe { pair(allocate, release, req, byte)? });
            }
        }
        let end = Instant::now();
        let expected = u64::from(byte) * self.items as u64;
        Protocol::require(sum == expected * reps as u64, "pair payload mismatch")?;
        Ok(Span {
            start,
            end,
            sum: sum / reps as u64,
        })
    }
}

// SAFETY: The two handles must share a release domain.
unsafe fn pair<A: Release>(allocate: &A, release: &A, req: AllocRequest, byte: u8) -> Result<u8> {
    let ptr = allocate.try_allocate(req.exact()).map_err(Error::other)?;
    // Keep the intermediate live state observable even for a local Cell whose
    // final balance after the pair is known to be zero. Same barrier on both arms.
    black_box(allocate);
    // SAFETY: This unique 64-byte block is writable. Only read its one initialized
    // byte; release once with the unchanged request in the caller-proven domain.
    unsafe {
        ptr.pointer().as_ptr().write(byte);
        let read = black_box(ptr.pointer()).as_ptr().read();
        release.release(ptr);
        Ok(read)
    }
}

pub struct Sample {
    datum: Datum,
    elapsed: Duration,
    stats: MemoryStats,
    upstream: Option<usize>,
}

impl Sample {
    pub fn new(datum: Datum, elapsed: Duration, stats: MemoryStats) -> Self {
        Self {
            datum,
            elapsed,
            stats,
            upstream: None,
        }
    }

    pub fn audited(mut self, upstream: Option<usize>) -> Self {
        self.upstream = upstream;
        self
    }

    pub fn timed(self) -> (Datum, Duration) {
        (self.datum, self.elapsed)
    }

    pub fn report(&self, out: &mut Output, work: &Workload<'_>, name: &str) -> Result<()> {
        let count = self.upstream;
        Protocol::require(
            count == Some(self.datum.units_per_iter as usize),
            "invalid independently audited unit count",
        )?;
        let mut observe = |key, unit, value| Protocol::emit(out, work, name, (key, unit), value);
        observe("upstream.allocations", "calls", count)?;
        observe("upstream.releases", "calls", count)?;
        observe("live.bytes", "bytes", self.stats.live_requested_bytes())?;
        observe("live.blocks", "blocks", self.stats.live_blocks())?;
        observe("peak", "bytes", self.stats.peak_live_bytes())?;
        observe("failed", "requests", self.stats.failed_requests())
    }

    pub fn check_empty(stats: MemoryStats) -> Result<()> {
        Protocol::require(
            stats.live_requested_bytes() == Some(0)
                && stats.live_blocks() == Some(0)
                && stats.failed_requests() == Some(0)
                && !stats.counters_saturated(),
            "unbalanced or saturated stats",
        )
    }
}
