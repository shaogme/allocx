//! Measure common forest operations under the same System growth semantics.

mod audit;
mod backend;
mod roots;
mod timing;

use std::{
    alloc::{GlobalAlloc, Layout, System},
    env,
    io::{Error, Result},
};

use allocx_bench::{BenchConfig, Output, Stage, pin_current_worker};

use audit::Audit;
use roots::Roots;
use timing::Timing;

struct CopySystem;

#[global_allocator]
static GLOBAL: CopySystem = CopySystem;

// SAFETY: System is the only source. Inherited GlobalAlloc growth
// allocates/copies/frees as the explicit HostSystem endpoint does.
unsafe impl GlobalAlloc for CopySystem {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Identical validated layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: The caller is returning this allocation to System.
        unsafe { System.dealloc(pointer, layout) }
    }
}

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("Use scripts/bench.py with allocx-indextree/indextree_ops:direct");
        return Ok(());
    };
    let input = config.inputs();
    if input.stage == Stage::Identity {
        println!("1,allocx-indextree,indextree_ops,direct,none");
        return Ok(());
    }
    if input.threads != 1 || input.cpus.len() != 1 || !input.params.is_empty() {
        return Err(Error::other(
            "indextree uses one worker and no suite parameters",
        ));
    }
    pin_current_worker(input.cpus[0])?;
    let mut output = Output::open(&config)?;
    match input.part.as_str() {
        "roots" | "root-protection" => Roots::run(&config, &mut output),
        "timing" => Timing::run(&config, &mut output),
        "audit" => Audit::run(&config, &mut output),
        _ => Err(Error::other("unknown indextree benchmark part")),
    }
}
