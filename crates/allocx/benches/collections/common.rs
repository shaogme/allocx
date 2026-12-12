use core::{
    alloc::Layout,
    mem::size_of,
    ptr::{self, NonNull},
};
use std::{
    alloc::{GlobalAlloc, System, alloc, dealloc},
    env, fs,
    path::Path,
    process::Command,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use crate::{
    options::{BenchOptions, BenchmarkPart, BenchmarkSuite, WorkingSetMode},
    statistics::{PairedSample, Statistics},
};
use allocx::core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
    Release, ResizeRange,
};

const INITIAL_SAMPLES: usize = 30;
const MIN_BATCH_NANOS: u128 = 10_000;
const MAX_BATCH_RUNS: usize = 512;
const SHIM_MODE_NATIVE: usize = 0;
const SHIM_MODE_MOVE: usize = 1;

struct MeteredSystemAllocator;

static METERING: AtomicBool = AtomicBool::new(false);
static REALLOC_MODE: AtomicUsize = AtomicUsize::new(SHIM_MODE_NATIVE);
static ALLOCATION_CALLS: AtomicUsize = AtomicUsize::new(0);
static RELEASE_CALLS: AtomicUsize = AtomicUsize::new(0);
static REQUESTED_BYTES: AtomicUsize = AtomicUsize::new(0);
static REALLOC_CALLS: AtomicUsize = AtomicUsize::new(0);
static SHIM_CALLS: AtomicUsize = AtomicUsize::new(0);
static MOVED_BYTES: AtomicUsize = AtomicUsize::new(0);
static LIVE_BLOCKS: AtomicUsize = AtomicUsize::new(0);
static LIVE_REQUESTED_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_LIVE_BLOCKS: AtomicUsize = AtomicUsize::new(0);
static PEAK_REQUESTED_BYTES: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static GLOBAL_ALLOCATOR: MeteredSystemAllocator = MeteredSystemAllocator;

#[derive(Clone, Copy, Debug)]
pub(crate) struct SystemAllocator;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ResizeSystemAllocator;

#[derive(Clone, Copy)]
pub(crate) enum ReallocMode {
    Native,
    AllocateMoveRelease,
}

#[derive(Clone, Copy)]
pub(crate) struct AllocationStats {
    calls: usize,
    releases: usize,
    requested_bytes: usize,
    realloc_calls: usize,
    shim_calls: usize,
    moved_bytes: usize,
    live_blocks: usize,
    live_requested_bytes: usize,
    peak_live_blocks: usize,
    peak_requested_bytes: usize,
}

struct PairOperations<F, G> {
    std: F,
    allocx: G,
}

struct GrowthOperations<F, G, H> {
    native_std: F,
    shim_std: G,
    allocx: H,
}

struct SampleSet {
    pairs: Vec<PairedSample>,
    native: Vec<f64>,
}

struct PairCollection<'a> {
    workload: &'a str,
    end: usize,
    batch_runs: usize,
}

struct GrowthSample<'a> {
    workload: &'a str,
    index: usize,
    batch_runs: usize,
}

pub(crate) struct Harness {
    max_samples: usize,
    cache_items: usize,
    large_items: usize,
    last_level_cache_bytes: usize,
    last_level_cache_cpu: usize,
    single_cpu_affinity: bool,
    working_set: WorkingSetMode,
    gate_applicable: bool,
    seed: u64,
}

fn update_peak(counter: &AtomicUsize, value: usize) {
    let mut current = counter.load(Ordering::Relaxed);
    while value > current {
        match counter.compare_exchange_weak(current, value, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(actual) => current = actual,
        }
    }
}

impl AllocationStats {
    pub(crate) fn describe(self) -> String {
        format!(
            "allocations={}, releases={}, requested_bytes={}, realloc_calls={}, shim_calls={}, moved_bytes_estimate={}, live_blocks={}, live_requested_bytes={}, peak_live_blocks={}, peak_requested_bytes={}",
            self.calls,
            self.releases,
            self.requested_bytes,
            self.realloc_calls,
            self.shim_calls,
            self.moved_bytes,
            self.live_blocks,
            self.live_requested_bytes,
            self.peak_live_blocks,
            self.peak_requested_bytes
        )
    }

    pub(crate) fn difference(self, previous: Self) -> Self {
        Self {
            calls: self.calls.saturating_sub(previous.calls),
            releases: self.releases.saturating_sub(previous.releases),
            requested_bytes: self
                .requested_bytes
                .saturating_sub(previous.requested_bytes),
            realloc_calls: self.realloc_calls.saturating_sub(previous.realloc_calls),
            shim_calls: self.shim_calls.saturating_sub(previous.shim_calls),
            moved_bytes: self.moved_bytes.saturating_sub(previous.moved_bytes),
            live_blocks: self.live_blocks.saturating_sub(previous.live_blocks),
            live_requested_bytes: self
                .live_requested_bytes
                .saturating_sub(previous.live_requested_bytes),
            peak_live_blocks: self
                .peak_live_blocks
                .saturating_sub(previous.peak_live_blocks),
            peak_requested_bytes: self
                .peak_requested_bytes
                .saturating_sub(previous.peak_requested_bytes),
        }
    }

    pub(crate) fn calls(self) -> usize {
        self.calls
    }

    pub(crate) fn requested_bytes(self) -> usize {
        self.requested_bytes
    }

    pub(crate) fn live_requested_bytes(self) -> usize {
        self.live_requested_bytes
    }

    pub(crate) fn releases(self) -> usize {
        self.releases
    }

    pub(crate) fn live_blocks(self) -> usize {
        self.live_blocks
    }
}

impl SampleSet {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            pairs: Vec::with_capacity(capacity),
            native: Vec::with_capacity(capacity),
        }
    }
}

impl Harness {
    pub(crate) fn from_options(options: &BenchOptions) -> Self {
        let (detected_llc_bytes, last_level_cache_cpu, single_cpu_affinity) =
            detect_last_level_cache();
        let last_level_cache_bytes = options
            .last_level_cache_bytes()
            .unwrap_or(detected_llc_bytes);
        let default_large_items = last_level_cache_bytes
            .checked_div(size_of::<u32>())
            .unwrap_or(0)
            .saturating_add(1)
            .max(1_048_576);
        Self {
            max_samples: options.max_samples(),
            cache_items: options.cache_items(),
            large_items: default_large_items,
            last_level_cache_bytes,
            last_level_cache_cpu,
            single_cpu_affinity,
            working_set: options.working_set(),
            gate_applicable: options.working_set() == WorkingSetMode::Full
                && options.part() == BenchmarkPart::All
                && options.items().is_none()
                && (options.suites().contains(&BenchmarkSuite::Btree)
                    || options.suites().contains(&BenchmarkSuite::Bplus)),
            seed: options.seed(),
        }
    }

    pub(crate) fn cache_items(&self) -> usize {
        self.cache_items
    }

    pub(crate) fn large_items(&self) -> usize {
        self.large_items
    }

    pub(crate) fn last_level_cache_bytes(&self) -> usize {
        self.last_level_cache_bytes
    }

    pub(crate) fn set_gate_eligible(&mut self, eligible: bool) {
        self.gate_applicable &= eligible;
    }

    pub(crate) fn has_single_cpu_affinity(&self) -> bool {
        self.single_cpu_affinity
    }

    pub(crate) fn seed(&self) -> u64 {
        self.seed
    }

    pub(crate) fn set_mode(mode: ReallocMode) {
        set_realloc_mode(mode);
    }

    pub(crate) fn print_metadata(&self) {
        let rustc_metadata = Command::new("rustc").arg("-Vv").output();
        let rustc_metadata = rustc_metadata
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        let version = metadata_value(&rustc_metadata, "release");
        let target = env::var("ALLOCX_BENCH_TARGET")
            .unwrap_or_else(|_| metadata_value(&rustc_metadata, "host"));
        let cargo_version = command_line("cargo", &[("-V", "")]);
        let kernel = command_line("uname", &[("-sr", "")]);
        let cpu = fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|contents| {
                contents
                    .lines()
                    .find_map(|line| line.strip_prefix("model name\t: ").map(str::to_owned))
            })
            .unwrap_or_else(|| "unavailable".to_owned());
        let affinity = fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|contents| {
                contents
                    .lines()
                    .find_map(|line| line.strip_prefix("Cpus_allowed_list:\t").map(str::to_owned))
            })
            .unwrap_or_else(|| {
                env::var("ALLOCX_BENCH_CPUSET").unwrap_or_else(|_| "not-recorded".to_owned())
            });
        println!("meta,rustc,{version}");
        println!("meta,cargo,{cargo_version}");
        println!("meta,target,{target}");
        println!("meta,os_kernel,{}", kernel.replace(',', ";"));
        println!("meta,cpu,{}", cpu.replace(',', ";"));
        println!("meta,affinity,{affinity}");
        println!(
            "meta,cpu_pinning,{}; use taskset -c <cpu> to pin a run",
            if affinity.contains('-') || affinity.contains(',') {
                "not-pinned"
            } else {
                "single-cpu-affinity"
            }
        );
        println!(
            "meta,last_level_cache_bytes,{};cache_cpu={};source=/sys/devices/system/cpu/cpu{}/cache",
            self.last_level_cache_bytes, self.last_level_cache_cpu, self.last_level_cache_cpu
        );
        println!("meta,requested_working_set,{}", self.working_set.name());
        println!("meta,seed,{:#x}", self.seed);
        println!(
            "meta,allocator,System; allocx reports Release default helper and prefix-only System.realloc override with helper fallback for other ranges; std same-capability growth uses GlobalAlloc allocate/copy/deallocate; std native reference uses System.realloc"
        );
        println!(
            "meta,optimization,profile=bench;opt-level={};debug-assertions={};codegen-units={};lto={};RUSTFLAGS={}",
            env::var("CARGO_PROFILE_BENCH_OPT_LEVEL")
                .unwrap_or_else(|_| "3 (Cargo default)".to_owned()),
            env::var("CARGO_PROFILE_BENCH_DEBUG_ASSERTIONS")
                .unwrap_or_else(|_| "false (Cargo default)".to_owned()),
            env::var("CARGO_PROFILE_BENCH_CODEGEN_UNITS").unwrap_or_else(|_| "default".to_owned()),
            env::var("CARGO_PROFILE_BENCH_LTO")
                .unwrap_or_else(|_| "false (Cargo default)".to_owned()),
            env::var("RUSTFLAGS").unwrap_or_else(|_| "unset".to_owned())
        );
        println!(
            "meta,order,one warmup per implementation; paired samples alternate std-first and allocx-first; bootstrap resamples={}",
            Statistics::bootstrap_resamples()
        );
        println!(
            "meta,sample_policy,minimum={}; maximum={}; unresolved if paired-ratio 95% interval still includes 1.05",
            INITIAL_SAMPLES.min(self.max_samples),
            self.max_samples
        );
        println!(
            "meta,short_workloads,paired sides use the same adaptive repetition count up to {MAX_BATCH_RUNS} to target at least {MIN_BATCH_NANOS} ns per sample; reported duration is the fractional-ns average per operation"
        );
        println!(
            "meta,hardware_counters,unavailable; collect independently with perf stat when permitted; timing samples do not substitute for hardware counters"
        );
        println!(
            "meta,memory_profile,global requested-byte live peak and retained allocator pages are separate metrics"
        );
        println!("record_type,workload,sample,order,std_ns,allocx_ns,allocx_over_std,batch_runs");
    }

    pub(crate) fn run_pair<F, G>(&self, workload: &str, mut std_op: F, mut allocx_op: G)
    where
        F: FnMut() -> u128,
        G: FnMut() -> u128,
    {
        METERING.store(false, Ordering::Relaxed);
        set_realloc_mode(ReallocMode::AllocateMoveRelease);
        let gate_applicable = self.gate_applicable
            && (workload.starts_with("btree") || workload.starts_with("bplus"));
        let std_warmup = std_op();
        let allocx_warmup = allocx_op();
        let batch_runs = batch_runs(std_warmup, allocx_warmup);
        print_batch_metadata(workload, batch_runs);
        let mut operations = PairOperations {
            std: std_op,
            allocx: allocx_op,
        };
        let mut samples = SampleSet::with_capacity(self.max_samples);
        let initial_samples = INITIAL_SAMPLES.min(self.max_samples);
        self.collect_pairs(
            PairCollection {
                workload,
                end: initial_samples,
                batch_runs,
            },
            &mut operations,
            &mut samples,
        );
        loop {
            let interval =
                Statistics::bootstrap_interval(&samples.pairs, self.seed ^ stable_hash(workload));
            if !Statistics::crosses_gate(interval) || samples.pairs.len() >= self.max_samples {
                Statistics::print_summary(workload, &samples.pairs, interval, gate_applicable);
                break;
            }
            let next = (samples.pairs.len() + 10).min(self.max_samples);
            self.collect_pairs(
                PairCollection {
                    workload,
                    end: next,
                    batch_runs,
                },
                &mut operations,
                &mut samples,
            );
        }
    }

    pub(crate) fn run_growth_pair<F, G, H>(
        &self,
        workload: &str,
        mut native_std: F,
        mut shim_std: G,
        mut allocx: H,
    ) where
        F: FnMut() -> u128,
        G: FnMut() -> u128,
        H: FnMut() -> u128,
    {
        METERING.store(false, Ordering::Relaxed);
        set_realloc_mode(ReallocMode::Native);
        let _native_warmup = native_std();
        set_realloc_mode(ReallocMode::AllocateMoveRelease);
        let shim_warmup = shim_std();
        let allocx_warmup = allocx();
        let gate_applicable = self.gate_applicable
            && (workload.starts_with("btree") || workload.starts_with("bplus"));
        let batch_runs = batch_runs(shim_warmup, allocx_warmup);
        print_batch_metadata(workload, batch_runs);
        let mut operations = GrowthOperations {
            native_std,
            shim_std,
            allocx,
        };
        let mut samples = SampleSet::with_capacity(self.max_samples);
        let mut next_sample = 0;
        let initial_samples = INITIAL_SAMPLES.min(self.max_samples);
        while next_sample < initial_samples {
            self.collect_growth_sample(
                GrowthSample {
                    workload,
                    index: next_sample,
                    batch_runs,
                },
                &mut operations,
                &mut samples,
            );
            next_sample += 1;
        }
        loop {
            let interval =
                Statistics::bootstrap_interval(&samples.pairs, self.seed ^ stable_hash(workload));
            if !Statistics::crosses_gate(interval) || samples.pairs.len() >= self.max_samples {
                Statistics::print_summary(workload, &samples.pairs, interval, gate_applicable);
                Statistics::print_reference_summary(
                    workload,
                    "std-native-realloc",
                    &samples.native,
                );
                break;
            }
            let next = (samples.pairs.len() + 10).min(self.max_samples);
            while next_sample < next {
                self.collect_growth_sample(
                    GrowthSample {
                        workload,
                        index: next_sample,
                        batch_runs,
                    },
                    &mut operations,
                    &mut samples,
                );
                next_sample += 1;
            }
        }
    }

    pub(crate) fn profile<F, T>(&self, workload: &str, mut operation: F) -> (T, AllocationStats)
    where
        F: FnMut() -> T,
    {
        set_realloc_mode(ReallocMode::AllocateMoveRelease);
        reset_allocation_stats();
        METERING.store(true, Ordering::Relaxed);
        let result = operation();
        METERING.store(false, Ordering::Relaxed);
        let stats = allocation_stats();
        println!("profile,{workload},{}", stats.describe());
        (result, stats)
    }

    pub(crate) fn allocation_snapshot() -> AllocationStats {
        allocation_stats()
    }

    fn collect_pairs<F, G>(
        &self,
        collection: PairCollection<'_>,
        operations: &mut PairOperations<F, G>,
        samples: &mut SampleSet,
    ) where
        F: FnMut() -> u128,
        G: FnMut() -> u128,
    {
        let mut index = samples.pairs.len();
        while index < collection.end {
            set_realloc_mode(ReallocMode::AllocateMoveRelease);
            let (std_ns, allocx_ns) = if index.is_multiple_of(2) {
                (
                    average_duration(&mut operations.std, collection.batch_runs),
                    average_duration(&mut operations.allocx, collection.batch_runs),
                )
            } else {
                let allocx_ns = average_duration(&mut operations.allocx, collection.batch_runs);
                let std_ns = average_duration(&mut operations.std, collection.batch_runs);
                (std_ns, allocx_ns)
            };
            let sample = PairedSample { std_ns, allocx_ns };
            println!(
                "sample,{},{index},{},{std_ns:.3},{allocx_ns:.3},{:.6},{}",
                collection.workload,
                if index.is_multiple_of(2) {
                    "std-first"
                } else {
                    "allocx-first"
                },
                Statistics::ratio(sample),
                collection.batch_runs
            );
            samples.pairs.push(sample);
            index += 1;
        }
    }

    fn collect_growth_sample<F, G, H>(
        &self,
        input: GrowthSample<'_>,
        operations: &mut GrowthOperations<F, G, H>,
        samples: &mut SampleSet,
    ) where
        F: FnMut() -> u128,
        G: FnMut() -> u128,
        H: FnMut() -> u128,
    {
        set_realloc_mode(ReallocMode::AllocateMoveRelease);
        let (std_ns, allocx_ns) = if input.index.is_multiple_of(2) {
            let std_ns = average_duration(&mut operations.shim_std, input.batch_runs);
            let allocx_ns = average_duration(&mut operations.allocx, input.batch_runs);
            (std_ns, allocx_ns)
        } else {
            let allocx_ns = average_duration(&mut operations.allocx, input.batch_runs);
            let std_ns = average_duration(&mut operations.shim_std, input.batch_runs);
            (std_ns, allocx_ns)
        };
        set_realloc_mode(ReallocMode::Native);
        let native_ns = average_duration(&mut operations.native_std, input.batch_runs);
        println!(
            "sample,{},{},{},{std_ns:.3},{allocx_ns:.3},{:.6},{},native_std_ns={native_ns:.3}",
            input.workload,
            input.index,
            if input.index.is_multiple_of(2) {
                "std-shim-first"
            } else {
                "allocx-first"
            },
            Statistics::ratio(PairedSample { std_ns, allocx_ns }),
            input.batch_runs
        );
        samples.pairs.push(PairedSample { std_ns, allocx_ns });
        samples.native.push(native_ns);
    }
}

fn batch_runs(std_ns: u128, allocx_ns: u128) -> usize {
    let shortest = std_ns.min(allocx_ns).max(1);
    MIN_BATCH_NANOS
        .div_ceil(shortest)
        .min(MAX_BATCH_RUNS as u128) as usize
}

fn average_duration<F>(operation: &mut F, runs: usize) -> f64
where
    F: FnMut() -> u128,
{
    let total = (0..runs).fold(0_u128, |total, _| total.saturating_add(operation()));
    total as f64 / runs as f64
}

fn print_batch_metadata(workload: &str, runs: usize) {
    if runs > 1 {
        println!(
            "meta,batch,{workload},runs_per_side={runs}; averages individual operation durations to reduce timer quantization"
        );
    }
}

impl SystemAllocator {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl ResizeSystemAllocator {
    pub(crate) fn new() -> Self {
        Self
    }
}

impl Inspect for SystemAllocator {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        output.push_node(
            "benchmark::SystemAllocator",
            None,
            parent,
            MemoryStats::default(),
        );
    }
}

impl MeteredSystemAllocator {
    fn record_allocation(&self, size: usize) {
        if METERING.load(Ordering::Relaxed) {
            ALLOCATION_CALLS.fetch_add(1, Ordering::Relaxed);
            REQUESTED_BYTES.fetch_add(size, Ordering::Relaxed);
            let live_blocks = LIVE_BLOCKS.fetch_add(1, Ordering::Relaxed) + 1;
            let live_bytes = LIVE_REQUESTED_BYTES.fetch_add(size, Ordering::Relaxed) + size;
            update_peak(&PEAK_LIVE_BLOCKS, live_blocks);
            update_peak(&PEAK_REQUESTED_BYTES, live_bytes);
        }
    }

    fn record_release(&self, size: usize) {
        if METERING.load(Ordering::Relaxed) {
            RELEASE_CALLS.fetch_add(1, Ordering::Relaxed);
            let prior_blocks = LIVE_BLOCKS
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                    Some(value.saturating_sub(1))
                })
                .unwrap_or(0);
            let live_blocks = prior_blocks.saturating_sub(1);
            let prior_bytes = LIVE_REQUESTED_BYTES
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                    Some(value.saturating_sub(size))
                })
                .unwrap_or(0);
            let live_bytes = prior_bytes.saturating_sub(size);
            update_peak(&PEAK_LIVE_BLOCKS, live_blocks);
            update_peak(&PEAK_REQUESTED_BYTES, live_bytes);
        }
    }
}

// SAFETY: Allocation, reallocation, and release requests are forwarded to System with the
// original alignment and size contract. The shim allocates before releasing the old block.
unsafe impl GlobalAlloc for MeteredSystemAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The input layout is supplied by the global allocator contract.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            self.record_allocation(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        self.record_release(layout.size());
        // SAFETY: The pointer and layout were returned by this global allocator.
        unsafe { System.dealloc(pointer, layout) };
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if REALLOC_MODE.load(Ordering::Relaxed) == SHIM_MODE_MOVE && new_size > 0 {
            let new_layout = match Layout::from_size_align(new_size, layout.align()) {
                Ok(new_layout) => new_layout,
                Err(_) => return ptr::null_mut(),
            };
            // SAFETY: The new layout preserves the old alignment and has a valid non-zero size.
            let replacement = unsafe { System.alloc(new_layout) };
            if replacement.is_null() {
                return replacement;
            }
            // SAFETY: Both regions are live and non-overlapping; copy the initialized common prefix.
            unsafe { ptr::copy_nonoverlapping(pointer, replacement, layout.size().min(new_size)) };
            // SAFETY: The old pointer is live for exactly `layout` and ownership moves to replacement.
            unsafe { System.dealloc(pointer, layout) };
            if METERING.load(Ordering::Relaxed) {
                self.record_allocation(new_size);
                self.record_release(layout.size());
                REALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
                SHIM_CALLS.fetch_add(1, Ordering::Relaxed);
                MOVED_BYTES.fetch_add(layout.size().min(new_size), Ordering::Relaxed);
            }
            return replacement;
        }
        // SAFETY: The live allocation and new size satisfy GlobalAlloc::realloc's contract.
        let replacement = unsafe { System.realloc(pointer, layout, new_size) };
        if !replacement.is_null() && METERING.load(Ordering::Relaxed) {
            record_resize(layout.size(), new_size, replacement != pointer);
        }
        replacement
    }
}

// SAFETY: Each request is forwarded unchanged to the active process global allocator.
unsafe impl Allocate for SystemAllocator {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: Core only constructs non-zero requests with valid alignments.
        let pointer = unsafe { alloc(*request.layout()) };
        NonNull::new(pointer).ok_or(AllocError::exhausted())
    }
}

// SAFETY: The caller supplies the unique live block and the exact original request.
unsafe impl Release for SystemAllocator {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The live block was allocated with this exact request from the global allocator.
        unsafe { dealloc(pointer.as_ptr(), *request.layout()) };
    }
}

// SAFETY: Every request is forwarded unchanged to the same process-global allocation domain.
unsafe impl Allocate for ResizeSystemAllocator {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        SystemAllocator::new().try_allocate(request)
    }
}

// SAFETY: Allocation and release share the same System domain as SystemAllocator. The override
// uses System.realloc only when its prefix mapping and alignment are directly representable.
unsafe impl Release for ResizeSystemAllocator {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller supplies the unique live block and exact original request.
        unsafe { SystemAllocator::new().release(pointer, request) };
    }

    unsafe fn try_resize(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        let prefix = match ranges {
            [range] => Some(range),
            [range, trailing] if trailing.len == 0 => Some(range),
            _ => None,
        };
        let Some(range) = prefix else {
            // SAFETY: The default helper validates and applies the caller's complete mapping.
            return unsafe { self.try_resize_via_allocate_copy_release(pointer, old, new, ranges) };
        };
        if range.source_offset != 0
            || range.destination_offset != 0
            || old.layout().align() != new.layout().align()
        {
            // SAFETY: The default helper validates and applies ranges this fast path cannot map.
            return unsafe { self.try_resize_via_allocate_copy_release(pointer, old, new, ranges) };
        }

        // SAFETY: The old block came from the same System allocation domain; equal alignment
        // preserves the realloc contract, and failure leaves the old block live and unchanged.
        let resized =
            unsafe { System.realloc(pointer.as_ptr(), *old.layout(), new.layout().size()) };
        let Some(resized) = NonNull::new(resized) else {
            return Err(AllocError::exhausted());
        };
        record_external_resize(old.layout().size(), new.layout().size(), pointer != resized);
        Ok(resized)
    }
}

fn set_realloc_mode(mode: ReallocMode) {
    let value = match mode {
        ReallocMode::Native => SHIM_MODE_NATIVE,
        ReallocMode::AllocateMoveRelease => SHIM_MODE_MOVE,
    };
    REALLOC_MODE.store(value, Ordering::Relaxed);
}

fn allocation_stats() -> AllocationStats {
    AllocationStats {
        calls: ALLOCATION_CALLS.load(Ordering::Relaxed),
        releases: RELEASE_CALLS.load(Ordering::Relaxed),
        requested_bytes: REQUESTED_BYTES.load(Ordering::Relaxed),
        realloc_calls: REALLOC_CALLS.load(Ordering::Relaxed),
        shim_calls: SHIM_CALLS.load(Ordering::Relaxed),
        moved_bytes: MOVED_BYTES.load(Ordering::Relaxed),
        live_blocks: LIVE_BLOCKS.load(Ordering::Relaxed),
        live_requested_bytes: LIVE_REQUESTED_BYTES.load(Ordering::Relaxed),
        peak_live_blocks: PEAK_LIVE_BLOCKS.load(Ordering::Relaxed),
        peak_requested_bytes: PEAK_REQUESTED_BYTES.load(Ordering::Relaxed),
    }
}

fn reset_allocation_stats() {
    ALLOCATION_CALLS.store(0, Ordering::Relaxed);
    RELEASE_CALLS.store(0, Ordering::Relaxed);
    REQUESTED_BYTES.store(0, Ordering::Relaxed);
    REALLOC_CALLS.store(0, Ordering::Relaxed);
    SHIM_CALLS.store(0, Ordering::Relaxed);
    MOVED_BYTES.store(0, Ordering::Relaxed);
    LIVE_BLOCKS.store(0, Ordering::Relaxed);
    LIVE_REQUESTED_BYTES.store(0, Ordering::Relaxed);
    PEAK_LIVE_BLOCKS.store(0, Ordering::Relaxed);
    PEAK_REQUESTED_BYTES.store(0, Ordering::Relaxed);
}

fn record_external_resize(old_size: usize, new_size: usize, moved: bool) {
    if !METERING.load(Ordering::Relaxed) {
        return;
    }
    record_resize(old_size, new_size, moved);
}

fn record_resize(old_size: usize, new_size: usize, moved: bool) {
    ALLOCATION_CALLS.fetch_add(1, Ordering::Relaxed);
    RELEASE_CALLS.fetch_add(1, Ordering::Relaxed);
    REQUESTED_BYTES.fetch_add(new_size, Ordering::Relaxed);
    REALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
    let live_bytes = LIVE_REQUESTED_BYTES
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            Some(value.saturating_sub(old_size).saturating_add(new_size))
        })
        .unwrap_or(0)
        .saturating_sub(old_size)
        .saturating_add(new_size);
    update_peak(&PEAK_REQUESTED_BYTES, live_bytes);
    if moved {
        MOVED_BYTES.fetch_add(old_size.min(new_size), Ordering::Relaxed);
    }
}

fn metadata_value(metadata: &str, key: &str) -> String {
    let prefix = format!("{key}: ");
    metadata
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or("unknown")
        .to_owned()
}

fn detect_last_level_cache() -> (usize, usize, bool) {
    let allowed_cpus = fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("Cpus_allowed_list:\t").map(str::to_owned))
        });
    let single_cpu_affinity = allowed_cpus
        .as_deref()
        .is_some_and(|list| !list.contains(',') && !list.contains('-'));
    let cpu = allowed_cpus
        .as_deref()
        .and_then(|list| list.split([',', '-']).next())
        .and_then(|first| first.parse::<usize>().ok())
        .unwrap_or(0);
    let root = format!("/sys/devices/system/cpu/cpu{cpu}/cache");
    let cache_root = Path::new(&root);
    let entries = match fs::read_dir(cache_root) {
        Ok(entries) => entries,
        Err(_) => return (0, cpu, single_cpu_affinity),
    };
    for entry in entries.flatten() {
        let directory = entry.path();
        let level = fs::read_to_string(directory.join("level")).unwrap_or_default();
        if level.trim() == "3" {
            let size = fs::read_to_string(directory.join("size")).unwrap_or_default();
            return (parse_cache_size(size.trim()), cpu, single_cpu_affinity);
        }
    }
    (0, cpu, single_cpu_affinity)
}

fn parse_cache_size(value: &str) -> usize {
    let Some(suffix) = value.chars().last() else {
        return 0;
    };
    let multiplier = match suffix {
        'K' | 'k' => 1_024,
        'M' | 'm' => 1_048_576,
        _ => return value.parse::<usize>().unwrap_or(0),
    };
    value[..value.len() - 1]
        .parse::<usize>()
        .unwrap_or(0)
        .saturating_mul(multiplier)
}

fn command_line(program: &str, args: &[(&str, &str)]) -> String {
    let mut command = Command::new(program);
    for (argument, value) in args {
        command.arg(argument);
        if !value.is_empty() {
            command.arg(value);
        }
    }
    command
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_else(|| "unavailable".to_owned())
}

fn stable_hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    })
}
