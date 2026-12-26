//! Compare the direct, table-relative map against upstream Basic SlotMap.

mod audit;
mod deletion;
mod timing;

use std::{
    alloc::{GlobalAlloc, Layout, System},
    env,
    io::{Error, Result},
};

use allocx_bench::{BenchConfig, Output, Stage, pin_current_worker};

use audit::Audit;
use deletion::Deletion;
use timing::Timing;

struct CopySystem;

#[global_allocator]
static GLOBAL: CopySystem = CopySystem;

// SAFETY: The benchmark uses System throughout and inherits GlobalAlloc's
// allocate/copy/deallocate resize, matching HostSystem's growth semantics.
unsafe impl GlobalAlloc for CopySystem {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Same layout, which the caller has already validated.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: The block came from System with this layout.
        unsafe { System.dealloc(pointer, layout) }
    }
}

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("Use scripts/bench.py with allocx-slotmap/slotmap_ops:direct");
        return Ok(());
    };
    let input = config.inputs();
    if input.stage == Stage::Identity {
        println!("1,allocx-slotmap,slotmap_ops,direct,none");
        return Ok(());
    }
    if input.threads != 1 || input.cpus.len() != 1 || !input.params.is_empty() {
        return Err(Error::other(
            "slotmap requires one pinned worker and no parameters",
        ));
    }
    pin_current_worker(input.cpus[0])?;
    let mut output = Output::open(&config)?;
    match input.part.as_str() {
        "timing" => Timing::run(&config, &mut output),
        "delete" => Deletion::run(&config, &mut output),
        "audit" => Audit::run(&config, &mut output),
        _ => Err(Error::other("unknown slotmap benchmark part")),
    }
}
