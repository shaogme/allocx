//! Match the default resize helper with GlobalAlloc's allocate/copy/free.
//! This policy is local to the benchmark, not to allocx-string itself.

mod edits;
mod refusal;
mod storage;
mod suite;

use std::{
    alloc::{GlobalAlloc, Layout, System},
    io::Result,
};

use allocx_bench::HostSystem;

use edits::Edit;
use refusal::Reject;
use suite::Run;

struct CopyOnly;

#[global_allocator]
static SYSTEM: CopyOnly = CopyOnly;

// SAFETY: delegate to one System domain with unchanged layouts; intentionally
// inherit GlobalAlloc::realloc rather than forwarding to System.realloc.
unsafe impl GlobalAlloc for CopyOnly {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller supplied a valid nonzero allocation layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the original System block is uniquely owned with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

fn main() -> Result<()> {
    Run::launch::<HostSystem>("string_ops", "copy", |run, out| {
        Edit::run(run, out)?;
        Reject::run(run, out)
    })
}
