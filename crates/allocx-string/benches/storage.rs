//! Replay only. Requested bytes are not RSS. Copying briefly owns both
//! requests; native realloc is one logical replacement with unknown internals.

use std::{
    cell::Cell,
    io::{Error, Result as IoResult},
};

use allocx_bench::{Observation, Output, Workload};
use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, LiveBlock, Release, ResizeRange,
    replace_via_copy, validate_resize_ranges,
};

pub(super) struct Mapping;

impl Mapping {
    pub(super) fn prefix(old: AllocRequest, new: AllocRequest, ranges: &[ResizeRange]) -> bool {
        old.layout().align() == new.layout().align()
            && ranges
                .iter()
                .all(|r| r.len == 0 || (r.source_offset == 0 && r.destination_offset == 0))
    }
}

#[derive(Default)]
pub(super) struct Capacity {
    steps: Vec<(usize, usize)>,
    prior_len: usize,
    preserved: usize,
    old_capacities: usize,
}

impl Capacity {
    pub(super) fn reserved_for(&self, bytes: usize) -> bool {
        matches!(self.steps.as_slice(), [(0, cap)] if *cap >= bytes)
    }

    pub(super) fn observe(&mut self, len: usize, capacity: usize) {
        let prior_capacity = self.steps.last().map_or(0, |&(_, cap)| cap);
        if capacity != prior_capacity {
            self.steps.push((len, capacity));
            self.preserved += self.prior_len;
            self.old_capacities += prior_capacity;
        }
        self.prior_len = len;
    }

    pub(super) fn report(
        &self,
        out: &mut Output,
        work: &Workload<'_>,
        side: &str,
        native: bool,
    ) -> IoResult<()> {
        for &(len, cap) in &self.steps {
            out.observation(
                work,
                side,
                Observation {
                    stage: "growth",
                    key: "capacity_at_byte_len",
                    index: len as u64,
                    value: Some(cap as u128),
                    unit: "byte",
                    quality: "exact",
                    reason: "",
                },
            )?;
        }
        out.observation(
            work,
            side,
            Observation {
                stage: "growth",
                key: "capacity_changes",
                index: 0,
                value: Some(self.steps.len() as u128),
                unit: "change",
                quality: "exact",
                reason: "",
            },
        )?;
        // For the std copy arm the default global realloc copies old capacity,
        // whereas the allocx helper copies the mapped, initialized prefix.
        let unknown_copy = native && self.steps.len() > 1;
        let copied = if side == "candidate" {
            self.preserved
        } else {
            self.old_capacities
        };
        out.observation(
            work,
            side,
            Observation {
                stage: "growth",
                key: "copy_path_bytes",
                index: 0,
                value: (!unknown_copy).then_some(copied as u128),
                unit: "byte",
                quality: "estimated",
                reason: if unknown_copy {
                    "native realloc movement is not observable"
                } else {
                    ""
                },
            },
        )
    }
}

pub(super) struct Meter<A> {
    inner: A,
    native: bool,
    ceiling: usize,
    allocs: Cell<usize>,
    frees: Cell<usize>,
    resizes: Cell<usize>,
    ranges: Cell<usize>,
    mapped: Cell<usize>,
    denied: Cell<usize>,
    live: Cell<usize>,
    peak: Cell<usize>,
}

impl<A: Default> Meter<A> {
    pub(super) fn new(native: bool, ceiling: usize) -> Self {
        Self {
            inner: A::default(),
            native,
            ceiling,
            allocs: Cell::default(),
            frees: Cell::default(),
            resizes: Cell::default(),
            ranges: Cell::default(),
            mapped: Cell::default(),
            denied: Cell::default(),
            live: Cell::default(),
            peak: Cell::default(),
        }
    }
}

impl<A> Meter<A> {
    pub(super) fn live(&self) -> usize {
        self.live.get()
    }

    pub(super) fn check(&self, history: &Capacity, cap: usize) -> IoResult<()> {
        let resizes = self.resizes.get();
        let allocs = if self.native { 1 } else { 1 + resizes };
        if self.live() != cap
            || self.allocs.get() != allocs
            || history.steps.len() != 1 + resizes
            || history.preserved != self.mapped.get()
            || self.ranges.get() != resizes
        {
            return Err(Error::other(
                "unexpected allocation, capacity or resize mapping",
            ));
        }
        Ok(())
    }

    pub(super) fn released(&self, denied: usize) -> IoResult<()> {
        if self.live() != 0 || self.allocs.get() != self.frees.get() || self.denied.get() != denied
        {
            return Err(Error::other(
                "unbalanced string requests or wrong rejection count",
            ));
        }
        Ok(())
    }

    pub(super) fn report(&self, out: &mut Output, work: &Workload<'_>) -> IoResult<()> {
        let mut emit = |key, value: usize, unit| {
            out.observation(
                work,
                "candidate",
                Observation {
                    stage: "drop",
                    key,
                    index: 0,
                    value: Some(value as u128),
                    unit,
                    quality: "exact",
                    reason: "",
                },
            )
        };
        emit("allocations", self.allocs.get(), "call")?;
        emit("releases", self.frees.get(), "call")?;
        emit("resizes", self.resizes.get(), "call")?;
        emit("resize_ranges", self.ranges.get(), "range")?;
        emit("mapped_bytes", self.mapped.get(), "byte")?;
        emit("peak_live_requests", self.peak.get(), "byte")?;
        emit("final_live_requests", self.live(), "byte")?;
        Ok(())
    }

    fn acquire(&self, bytes: usize) {
        self.live.set(self.live().saturating_add(bytes));
        self.peak.set(self.peak.get().max(self.live()));
    }
}

// SAFETY: refusal acquires nothing. Successful requests use the same inner domain.
unsafe impl<A: Allocate> Allocate for Meter<A> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        if goal.request().layout().size() > self.ceiling {
            self.denied.set(self.denied.get().saturating_add(1));
            return Err(AllocError::exhausted());
        }
        let ptr = self.inner.try_allocate(goal)?;
        self.allocs.set(self.allocs.get().saturating_add(1));
        self.acquire(goal.request().layout().size());
        Ok(ptr)
    }
}

// SAFETY: no allocation or panic during release. Only the original domain
// handles blocks and fallback copies observe their simultaneous lifetimes.
unsafe impl<A: Release> Release for Meter<A> {
    unsafe fn release(&self, current: LiveBlock) {
        let request = current.request();

        // SAFETY: the caller returns the exact inner allocation and request.
        unsafe { self.inner.release(current) };
        self.frees.set(self.frees.get().saturating_add(1));
        self.live
            .set(self.live().saturating_sub(request.layout().size()));
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_resize_ranges(current, goal, ranges)?;
        let old = current.request();
        let new = goal.request();

        if self.native && Mapping::prefix(old, new, ranges) {
            if new.layout().size() > self.ceiling {
                self.denied.set(self.denied.get().saturating_add(1));
                return Err(AllocError::exhausted());
            }
            // SAFETY: unchanged owner, layouts and mapping, inner checks ranges.
            unsafe { self.inner.try_resize(current, goal, ranges) }?;
            self.live
                .set(self.live().saturating_sub(old.layout().size()));
            self.acquire(new.layout().size());
        } else {
            // SAFETY: the same ownership, mapping and range requirements apply.
            (unsafe { replace_via_copy(self, current, goal, ranges) })?
        };
        self.resizes.set(self.resizes.get().saturating_add(1));
        self.ranges
            .set(self.ranges.get().saturating_add(ranges.len()));
        for range in ranges {
            self.mapped.set(self.mapped.get().saturating_add(range.len));
        }
        Ok(())
    }
}
