//! Default resize: the std arm also allocates, copies and releases on growth.
//! The allocator is confined to this binary; no instrumentation in timed code.

mod edits;
mod meter;
mod refusal;
mod suite;

use std::{
    alloc::{GlobalAlloc, Layout, System},
    io::Result,
};

use allocx_bench::HostSystem;

use edits::Edit;
use refusal::Reject;
use suite::Run;

struct CopySystem;

#[global_allocator]
static GLOBAL: CopySystem = CopySystem;

// SAFETY: every block is allocated and released by System with the same layout.
// Inherit GlobalAlloc::realloc (allocate/copy/deallocate), not System's override.
unsafe impl GlobalAlloc for CopySystem {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded nonzero layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: this allocation came from System with this layout.
        unsafe { System.dealloc(pointer, layout) }
    }
}

fn main() -> Result<()> {
    Run::execute::<HostSystem>("vec_ops", "copy", |run, output| {
        Edit::run(run, output)?;
        Reject::run(run, output)
    })
}
