//! Native reallocation on both sides. Do not pool these results with vec_ops.

mod meter;
mod suite;

use std::{
    alloc::{GlobalAlloc, System},
    io::Result as IoResult,
    ptr::NonNull,
};

use allocx_bench::HostSystem;
use allocx_core::{
    AllocError, AllocGoal, Allocate, LiveBlock, Release, ResizeRange, replace_via_copy,
    validate_resize_ranges,
};

use suite::Run;

#[global_allocator]
static GLOBAL: System = System;

#[derive(Default)]
struct Native;

// SAFETY: same System allocation domain as HostSystem, with the same requests.
unsafe impl Allocate for Native {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        HostSystem.try_allocate(goal)
    }
}

// SAFETY: System owns all original and replacement blocks, including fallbacks.
unsafe impl Release for Native {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: exact original layout and System domain.
        unsafe { HostSystem.release(current) }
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
        let ptr = current.pointer();

        if !Run::is_prefix(old, new, ranges) {
            // SAFETY: all original resize preconditions are forwarded unchanged.
            return unsafe { replace_via_copy(self, current, goal, ranges) };
        }
        // SAFETY: System with the original layout, identical alignment and nonzero
        // new size. realloc preserves this prefix; failure leaves the old block live.
        let resized = unsafe { System.realloc(ptr.as_ptr(), *old.layout(), new.layout().size()) };
        let result = NonNull::new(resized).ok_or_else(AllocError::exhausted)?;
        // SAFETY: The System allocation has moved to the new exact layout.
        *current = unsafe { LiveBlock::issue(result, goal, new.layout().size()) };
        Ok(())
    }
}

fn main() -> IoResult<()> {
    Run::execute::<Native>("vec_native", "realloc", |_, _| Ok(()))
}
