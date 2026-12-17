//! Per-vector request accounting, never used by the timing arm. A native
//! realloc is one logical replacement: no claim about the allocator's RSS or
//! transient internal scratch. The helper's two simultaneous blocks are real.

use std::{cell::Cell, io::Result as IoResult};

use allocx_bench::{Observation, Output, Workload};
use allocx_core::{
    AllocError, AllocGoal, Allocate, LiveBlock, Release, ResizeRange, replace_via_copy,
    validate_resize_ranges,
};

use super::suite::Run;

#[derive(Default)]
pub(super) struct Meter<A> {
    backend: A,
    native: bool,
    enabled: Cell<bool>,
    rejects: Cell<usize>,
    allocs: Cell<usize>,
    frees: Cell<usize>,
    resizes: Cell<usize>,
    native_calls: Cell<usize>,
    live: Cell<usize>,
    peak: Cell<usize>,
}

impl<A: Default> Meter<A> {
    pub(super) fn new(native: bool) -> Self {
        let meter = Self {
            native,
            ..Self::default()
        };
        meter.enable(true);
        meter
    }
}

impl<A> Meter<A> {
    pub(super) fn live(&self) -> usize {
        self.live.get()
    }

    pub(super) fn enable(&self, enabled: bool) {
        self.enabled.set(enabled);
    }

    pub(super) fn rejects(&self) -> usize {
        self.rejects.get()
    }

    pub(super) fn released(&self) -> IoResult<()> {
        Run::ensure(
            self.live() == 0 && self.frees.get() == self.allocs.get(),
            "unbalanced request ledger",
        )
    }

    pub(super) fn report(&self, out: &mut Output, work: &Workload<'_>) -> IoResult<()> {
        let native = self.native_calls.get();
        Run::ensure(
            !self.native || native == self.resizes.get(),
            "unexpected resize fallback",
        )?;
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
        for (key, value) in [
            ("allocate_calls", self.allocs.get()),
            ("release_calls", self.frees.get()),
            ("resize_calls", self.resizes.get()),
            ("native_realloc_calls", native),
        ] {
            emit(key, value, "call")?;
        }
        emit("peak_live_requests", self.peak.get(), "byte")?;
        emit("final_live_requests", self.live(), "byte")?;
        Ok(())
    }

    fn add(&self, bytes: usize) {
        let live = self.live().saturating_add(bytes);
        self.live.set(live);
        self.peak.set(live.max(self.peak.get()));
    }
}

// SAFETY: denial acquires nothing; success forwards the original request to A.
unsafe impl<A: Allocate> Allocate for Meter<A> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        if !self.enabled.get() {
            self.rejects.set(self.rejects().saturating_add(1));
            return Err(AllocError::exhausted());
        }
        let ptr = self.backend.try_allocate(goal)?;
        self.allocs.set(self.allocs.get().saturating_add(1));
        self.add(goal.request().layout().size());
        Ok(ptr)
    }
}

// SAFETY: every block stays in the inner domain, including fallback moves;
// Cell updates do not allocate or unwind and use no global accounting.
unsafe impl<A: Release> Release for Meter<A> {
    unsafe fn release(&self, current: LiveBlock) {
        let request = current.request();

        // SAFETY: exact original request and live allocation from A.
        unsafe { self.backend.release(current) };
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

        self.resizes.set(self.resizes.get().saturating_add(1));
        if self.native && Run::is_prefix(old, new, ranges) {
            // SAFETY: A holds the original block; the mapping and requests are unchanged.
            unsafe { self.backend.try_resize(current, goal, ranges) }?;
            self.native_calls
                .set(self.native_calls.get().saturating_add(1));
            self.live
                .set(self.live().saturating_sub(old.layout().size()));
            self.add(new.layout().size());
            return Ok(());
        }
        // SAFETY: forward the complete mapping to the default helper on this meter.
        unsafe { replace_via_copy(self, current, goal, ranges) }
    }
}
