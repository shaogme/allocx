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
    AllocError, AllocRequest, Allocate, Release, ResizeRange, validate_resize_ranges,
};

use suite::Run;

#[global_allocator]
static GLOBAL: System = System;

#[derive(Default)]
struct Native;

// SAFETY: same System allocation domain as HostSystem, with the same requests.
unsafe impl Allocate for Native {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        HostSystem.try_allocate(request)
    }
}

// SAFETY: System owns all original and replacement blocks, including fallbacks.
unsafe impl Release for Native {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        // SAFETY: exact original layout and System domain.
        unsafe { HostSystem.release(ptr, request) }
    }

    unsafe fn try_resize(
        &self,
        ptr: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        validate_resize_ranges(old, new, ranges)?;
        if !Run::is_prefix(old, new, ranges) {
            // SAFETY: all original resize preconditions are forwarded unchanged.
            return unsafe { self.try_resize_via_allocate_copy_release(ptr, old, new, ranges) };
        }
        // SAFETY: System with the original layout, identical alignment and nonzero
        // new size. realloc preserves this prefix; failure leaves the old block live.
        let resized = unsafe { System.realloc(ptr.as_ptr(), *old.layout(), new.layout().size()) };
        NonNull::new(resized).ok_or_else(AllocError::exhausted)
    }
}

fn main() -> IoResult<()> {
    Run::execute::<Native>("vec_native", "realloc", |_, _| Ok(()))
}
