#![deny(unsafe_op_in_unsafe_fn)]

use core::{alloc::Layout, ptr::NonNull};
use std::{
    alloc::{alloc, dealloc},
    env,
    hint::black_box,
    process::exit,
    time::Instant,
    vec::Vec,
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, InspectReport,
    MemoryStats, Release,
};
use allocx_stats::Stats;

const REQUEST_SIZE: usize = 64;
const REQUEST_ALIGNMENT: usize = 16;
const DEFAULT_ITERATIONS: usize = 100_000;

struct PairRun {
    elapsed_ns: u128,
    samples_ns: Vec<u128>,
}

#[derive(Clone, Copy)]
struct InspectBuffers {
    nodes: usize,
    counters: usize,
}

struct InspectRun {
    elapsed_ns: u128,
    report: InspectReport,
}

struct SystemAllocator;

// SAFETY: The benchmark allocator returns a unique block for each successful exact request.
unsafe impl Allocate for SystemAllocator {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: `request` is a validated non-zero layout.
        NonNull::new(unsafe { alloc(*request.layout()) }).ok_or_else(AllocError::exhausted)
    }
}

// SAFETY: Every pointer is returned to the same system allocator with its original layout.
unsafe impl Release for SystemAllocator {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller supplies the unique live pointer and its exact allocation request.
        unsafe { dealloc(pointer.as_ptr(), *request.layout()) };
    }
}

impl Inspect for SystemAllocator {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        output.push_node(
            "allocx-stats-bench::SystemAllocator",
            None,
            parent,
            MemoryStats::default(),
        );
    }
}

fn main() {
    let iterations = match parse_iterations() {
        Ok(iterations) => iterations,
        Err(error) => {
            eprintln!("{error}");
            exit(2);
        }
    };
    if let Err(error) = run(iterations) {
        eprintln!("Stats benchmark failed: {error}");
        exit(1);
    }
}

fn parse_iterations() -> Result<usize, &'static str> {
    let mut iterations = DEFAULT_ITERATIONS;
    for argument in env::args().skip(1) {
        if argument == "--bench" {
            continue;
        }
        let Some((key, value)) = argument.split_once('=') else {
            return Err("expected --iterations=N");
        };
        if key != "--iterations" {
            return Err("expected --iterations=N");
        }
        iterations = value
            .parse::<usize>()
            .map_err(|_| "iteration count must be an integer")?;
    }
    if iterations == 0 {
        return Err("iteration count must be positive");
    }
    Ok(iterations)
}

fn run(iterations: usize) -> Result<(), String> {
    let layout = Layout::from_size_align(REQUEST_SIZE, REQUEST_ALIGNMENT)
        .map_err(|_| String::from("benchmark layout is invalid"))?;
    let request =
        AllocRequest::try_new(layout).map_err(|_| String::from("benchmark request is invalid"))?;
    let system = SystemAllocator;
    let stats = Stats::new(SystemAllocator);

    let direct_pairs = measure_pairs(&system, request, iterations)?;
    let stats_pairs = measure_pairs(&stats, request, iterations)?;
    print_pairs("direct", &direct_pairs, iterations);
    print_pairs("stats", &stats_pairs, iterations);

    let full = InspectBuffers {
        nodes: 2,
        counters: 10,
    };
    let truncated = InspectBuffers {
        nodes: 1,
        counters: 1,
    };
    let direct_inspect = measure_inspect(&system, full, iterations)?;
    let stats_inspect = measure_inspect(&stats, full, iterations)?;
    let stats_truncated = measure_inspect(&stats, truncated, iterations)?;
    print_inspect("direct", full, &direct_inspect, iterations);
    print_inspect("stats-full", full, &stats_inspect, iterations);
    print_inspect("stats-truncated", truncated, &stats_truncated, iterations);

    if !stats_truncated.report.nodes_truncated() || !stats_truncated.report.counters_truncated() {
        return Err(String::from(
            "short Inspect buffers did not report both truncations",
        ));
    }
    Ok(())
}

fn measure_pairs<A: Allocate + Release>(
    allocator: &A,
    request: AllocRequest,
    iterations: usize,
) -> Result<PairRun, String> {
    let mut samples_ns = Vec::with_capacity(iterations);
    let start = Instant::now();
    for _ in 0..iterations {
        let operation_start = Instant::now();
        let pointer = allocator
            .try_allocate(request)
            .map_err(|error| format!("allocation failed: {error}"))?;
        // SAFETY: The allocation is uniquely owned and uses the same request on release.
        unsafe { allocator.release(pointer, request) };
        samples_ns.push(black_box(operation_start.elapsed().as_nanos()));
    }
    Ok(PairRun {
        elapsed_ns: start.elapsed().as_nanos(),
        samples_ns,
    })
}

fn measure_inspect<A: Inspect>(
    allocator: &A,
    buffers: InspectBuffers,
    iterations: usize,
) -> Result<InspectRun, String> {
    let mut nodes = vec![None; buffers.nodes];
    let mut counters = vec![None; buffers.counters];
    let start = Instant::now();
    let mut report = InspectReport::default();
    for _ in 0..iterations {
        nodes.fill(None);
        counters.fill(None);
        let mut output = InspectOutput::new(&mut nodes, &mut counters)
            .map_err(|_| String::from("Inspect benchmark buffers were not empty"))?;
        report = black_box(output.capture(black_box(allocator)));
    }
    Ok(InspectRun {
        elapsed_ns: start.elapsed().as_nanos(),
        report,
    })
}

fn print_pairs(label: &str, run: &PairRun, iterations: usize) {
    let mut samples = run.samples_ns.clone();
    samples.sort_unstable();
    let elapsed = run.elapsed_ns.max(1);
    let operations_per_second = iterations as u128 * 1_000_000_000 / elapsed;
    let mean_ns = elapsed / iterations as u128;
    let p50_ns = percentile(&samples, 50);
    let p99_ns = percentile(&samples, 99);
    println!(
        "case={label} operation=allocate-release iterations={iterations} pairs_per_second={operations_per_second} mean_ns={mean_ns} p50_ns={p50_ns} p99_ns={p99_ns}"
    );
}

fn print_inspect(label: &str, buffers: InspectBuffers, run: &InspectRun, iterations: usize) {
    let mean_ns = run.elapsed_ns / iterations as u128;
    println!(
        "case={label} operation=inspect iterations={iterations} node_capacity={} counter_capacity={} mean_ns={mean_ns} nodes_written={} counters_written={} nodes_truncated={} counters_truncated={}",
        buffers.nodes,
        buffers.counters,
        run.report.nodes_written(),
        run.report.counters_written(),
        run.report.nodes_truncated(),
        run.report.counters_truncated(),
    );
}

fn percentile(samples: &[u128], percentage: usize) -> u128 {
    let index = samples
        .len()
        .saturating_mul(percentage)
        .div_ceil(100)
        .saturating_sub(1);
    samples.get(index).copied().unwrap_or(0)
}
