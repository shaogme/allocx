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
    AllocError, AllocRequest, Allocate, Release, ResizeRange, validate_resize_ranges,
};

use storage::Mapping;
use suite::Run;

#[global_allocator]
static SYSTEM: System = System;

#[derive(Default)]
struct Native;

// SAFETY: all requests use the explicit System domain.
unsafe impl Allocate for Native {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        HostSystem.try_allocate(request)
    }
}

// SAFETY: every replacement and release preserves the System domain and
// forwards the exact original layout. Only identity-prefix mappings use realloc.
unsafe impl Release for Native {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        // SAFETY: this is the caller's live System block and original request.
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
        if !Mapping::prefix(old, new, ranges) {
            // SAFETY: the full caller mapping and ownership are forwarded.
            return unsafe { self.try_resize_via_allocate_copy_release(ptr, old, new, ranges) };
        }
        // SAFETY: same alignment, nonzero size, unique block. The validated
        // initialized prefix survives, and failure retains the original block.
        let next = unsafe { System.realloc(ptr.as_ptr(), *old.layout(), new.layout().size()) };
        NonNull::new(next).ok_or_else(AllocError::exhausted)
    }
}

fn main() -> IoResult<()> {
    Run::launch::<Native>("string_native", "realloc", |_, _| Ok(()))
}
