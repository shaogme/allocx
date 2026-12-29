//! Same-trace multigraph benchmarks and separate ownership audits.
mod audit;
mod fixture;
mod timing;
mod visit_sets;

use std::{
    alloc::{GlobalAlloc, Layout, System},
    env,
    io::{Error, Result},
};

use allocx_bench::{BenchConfig, Output, Stage, pin_current_worker};
use allocx_graph::{Directed, Undirected};
use petgraph::{Directed as UpDirected, Undirected as UpUndirected};

use audit::Audit;
use timing::Timing;
use visit_sets::VisitSets;

struct CopySystem;

#[global_allocator]
static GLOBAL: CopySystem = CopySystem;

// SAFETY: The comparator selects System and defaults to allocate/copy/deallocate
// on resize, as does HostSystem for the candidate.
unsafe impl GlobalAlloc for CopySystem {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The caller supplies a valid nonzero layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: The caller supplies the exact allocation layout.
        unsafe { System.dealloc(pointer, layout) }
    }
}

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("Use scripts/bench.py with allocx-graph/graph_ops:adjacency");
        return Ok(());
    };
    let input = config.inputs();
    if input.stage == Stage::Identity {
        println!("1,allocx-graph,graph_ops,adjacency,none");
        return Ok(());
    }
    if input.threads != 1 || input.cpus.len() != 1 || !input.params.is_empty() {
        return Err(Error::other("graph requires a single pinned worker"));
    }
    pin_current_worker(input.cpus[0])?;
    let mut output = Output::open(&config)?;
    match input.part.as_str() {
        "directed" => Timing::run::<Directed, UpDirected>(&config, &mut output),
        "undirected" => Timing::run::<Undirected, UpUndirected>(&config, &mut output),
        "visit-sets" => VisitSets::run(&config, &mut output),
        "audit" => Audit::run(&config, &mut output),
        _ => Err(Error::other("unknown graph benchmark part")),
    }
}
