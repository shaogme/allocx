//! Use System.realloc on both sides; no copy-only timings in this binary.

mod storage;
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

use storage::Mapping;
use suite::Run;

#[global_allocator]
static SYSTEM: System = System;

#[derive(Default)]
struct Native;

// SAFETY: all requests use the explicit System domain.
unsafe impl Allocate for Native {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        HostSystem.try_allocate(goal)
    }
}

// SAFETY: every replacement and release preserves the System domain and
// forwards the exact original layout. Only identity-prefix mappings use realloc.
unsafe impl Release for Native {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: this is the caller's live System block and original request.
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

        if !Mapping::prefix(old, new, ranges) {
            // SAFETY: the full caller mapping and ownership are forwarded.
            return unsafe { replace_via_copy(self, current, goal, ranges) };
        }
        // SAFETY: same alignment, nonzero size, unique block. The validated
        // initialized prefix survives, and failure retains the original block.
        let next = unsafe { System.realloc(ptr.as_ptr(), *old.layout(), new.layout().size()) };
        let result = NonNull::new(next).ok_or_else(AllocError::exhausted)?;
        // SAFETY: The System allocation has moved to the new exact layout.
        *current = unsafe { LiveBlock::issue(result, goal, new.layout().size()) };
        Ok(())
    }
}

fn main() -> IoResult<()> {
    Run::launch::<Native>("string_native", "realloc", |_, _| Ok(()))
}
