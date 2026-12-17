//! Two separate replays: comparison probes change the key type, so byte
//! accounting always replays plain u64 instead. Count successful requests in
//! the heap and batch domains, not std internals, oracle buffers or RSS.

use std::{cell::Cell, cmp::Ordering, io::Result as IoResult};

use allocx_bench::{Datum, HostSystem, Observation, Output, Workload};
use allocx_core::{AllocError, AllocGoal, Allocate, LiveBlock, Release};

use super::trajectory::{Case, Fixture, Op, Window};

fn metric(key: &'static str, value: usize, unit: &'static str) -> Observation<'static> {
    Observation {
        stage: "operation",
        key,
        index: 0,
        value: Some(value as u128),
        unit,
        quality: "exact",
        reason: "",
    }
}

#[derive(Default)]
pub(super) struct Comparisons(Cell<usize>);

#[derive(Clone, Copy)]
struct Key<'a> {
    value: u64,
    comparisons: &'a Comparisons,
}

impl From<Key<'_>> for u64 {
    fn from(key: Key<'_>) -> Self {
        key.value
    }
}

impl PartialEq for Key<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl Eq for Key<'_> {}

impl PartialOrd for Key<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Key<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        let count = &self.comparisons.0;
        count.set(count.get() + 1);
        self.value.cmp(&other.value)
    }
}

impl Window for &Comparisons {
    fn measure<R>(&mut self, body: impl FnOnce() -> R) -> R {
        // Reset after preparing the heap. The terminal check extracts integers
        // and never compares instrumented keys.
        self.0.set(0);
        body()
    }
}

impl Comparisons {
    pub(super) fn replay(
        case: &Case<'_>,
        work: &Workload<'_>,
        mut out: Option<&mut Output>,
    ) -> IoResult<Datum> {
        let counter = Self::default();
        let keys: Vec<_> = case
            .data()
            .iter()
            .map(|&value| Key {
                value,
                comparisons: &counter,
            })
            .collect();
        let mut record = |which, d: Datum| -> IoResult<()> {
            let count = counter.0.get();
            Fixture::ensure(
                d.digest == work.expected.digest
                    && d.units_per_iter == work.expected.units_per_iter,
                "comparison replay mismatch",
            )?;
            Fixture::ensure(
                (count == 0) == matches!(case.op(), Op::Peek),
                "unexpected Ord call count",
            )?;
            if let Some(out) = out.as_mut() {
                out.observation(work, which, metric("ord_calls", count, "call"))?;
            }
            Ok(())
        };
        if case.op().paired() {
            record("reference", case.reference(&keys, &mut &counter)?)?;
        }
        let result = case.candidate(&keys, HostSystem, &mut &counter)?;
        record("candidate", result)?;
        Ok(result)
    }
}

#[derive(Clone, Copy, Default)]
struct Snapshot {
    live: usize,
    peak: usize,
    allocs: usize,
    frees: usize,
}

#[derive(Default)]
pub(super) struct Meter {
    total: Cell<Snapshot>,
    before: Cell<Snapshot>,
    after: Cell<Snapshot>,
    deny: Cell<bool>,
    rejected: Cell<usize>,
}

// SAFETY: forward the exact request to HostSystem or reject before acquiring
// ownership. The bookkeeping itself is local, nonallocating and cannot unwind.
unsafe impl Allocate for Meter {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        if self.deny.get() {
            self.rejected.set(self.rejected.get().saturating_add(1));
            return Err(AllocError::exhausted());
        }
        let ptr = HostSystem.try_allocate(goal)?;
        let mut stats = self.total.get();
        stats.allocs = stats.allocs.saturating_add(1);
        stats.live = stats.live.saturating_add(goal.request().layout().size());
        stats.peak = stats.peak.max(stats.live);
        self.total.set(stats);
        Ok(ptr)
    }
}

// SAFETY: the default resize traverses this same ledger. No domain change,
// callbacks or panicking arithmetic during release.
unsafe impl Release for Meter {
    unsafe fn release(&self, current: LiveBlock) {
        let req = current.request();

        // SAFETY: caller supplies the original live request and pointer.
        unsafe { HostSystem.release(current) };
        let mut stats = self.total.get();
        stats.frees = stats.frees.saturating_add(1);
        stats.live = stats.live.saturating_sub(req.layout().size());
        self.total.set(stats);
    }
}

impl Window for &Meter {
    fn measure<R>(&mut self, body: impl FnOnce() -> R) -> R {
        self.before.set(self.total.get());
        let result = body();
        self.after.set(self.total.get());
        result
    }
}

impl Meter {
    pub(super) fn deny(&self, deny: bool) {
        self.deny.set(deny);
    }

    pub(super) fn rejected(&self) -> usize {
        self.rejected.get()
    }

    pub(super) fn live(&self) -> u64 {
        self.total.get().live as u64
    }

    pub(super) fn released(&self) -> IoResult<()> {
        let stats = self.total.get();
        Fixture::ensure(
            stats.live == 0 && stats.allocs == stats.frees,
            "unbalanced request ledger",
        )
    }

    pub(super) fn replay(
        case: &Case<'_>,
        work: &Workload<'_>,
        out: Option<&mut Output>,
    ) -> IoResult<Datum> {
        let meter = Self::default();
        let d = case.candidate(case.data(), &meter, &mut &meter)?;
        meter.released()?;
        let before = meter.before.get();
        let after = meter.after.get();
        let calls = after.allocs - before.allocs;
        let scratch = if matches!(case.op(), Op::Batch { .. }) {
            case.data().len() * size_of::<usize>()
        } else {
            0
        };
        match case.op() {
            Op::Push { reserved: false } => Fixture::ensure(calls > 1, "missing growth")?,
            Op::Batch {
                reserved: false, ..
            } => Fixture::ensure(
                calls == 1 && after.frees - before.frees == 1,
                "expected one destination replacement",
            )?,
            _ => Fixture::ensure(
                calls == 0 && after.live == before.live,
                "unexpected allocation",
            )?,
        }
        Fixture::ensure(
            d.digest == work.expected.digest && d.units_per_iter == work.expected.units_per_iter,
            "space replay mismatch",
        )?;
        if let Some(out) = out {
            for row in [
                metric("allocate_calls", calls, "call"),
                metric("release_calls", after.frees - before.frees, "call"),
                metric("live_before", before.live, "byte"),
                metric("live_after", after.live, "byte"),
                metric("peak_requests", after.peak, "byte"),
                metric("separate_scratch", scratch, "byte"),
            ] {
                out.observation(work, "candidate", row)?;
            }
            let total = meter.total.get();
            for row in [
                metric("total_allocate_calls", total.allocs, "call"),
                metric("total_release_calls", total.frees, "call"),
                metric("live_after_drop", total.live, "byte"),
            ] {
                out.observation(
                    work,
                    "candidate",
                    Observation {
                        stage: "lifecycle",
                        ..row
                    },
                )?;
            }
        }
        Ok(d)
    }
}
