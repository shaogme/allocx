use core::{
    alloc::Layout,
    ptr::NonNull,
    sync::atomic::{AtomicUsize, Ordering},
};
use std::{
    alloc::{alloc, dealloc},
    env,
    process::exit,
    thread,
    time::{Duration, Instant},
    vec::Vec,
};

use allocx_cache::{ThreadCache, ThreadCacheClass, ThreadCacheStorage};
use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
    Release,
};

const CLASS_COUNT: usize = 1;
const LOCAL_SLOTS: usize = 64;
const REMOTE_SLOTS: usize = 32;
const PRODUCERS: usize = 4;

struct CountingAllocator {
    allocations: AtomicUsize,
    releases: AtomicUsize,
    allocated_bytes: AtomicUsize,
    released_bytes: AtomicUsize,
}

type RemoteCache = ThreadCache<CountingAllocator, CLASS_COUNT, LOCAL_SLOTS, REMOTE_SLOTS>;

static UPSTREAM: CountingAllocator = CountingAllocator::new();
static LOCAL_STORAGE: ThreadCacheStorage<CountingAllocator, CLASS_COUNT, LOCAL_SLOTS, 0> =
    ThreadCacheStorage::new();
static REMOTE_STORAGE: ThreadCacheStorage<
    CountingAllocator,
    CLASS_COUNT,
    LOCAL_SLOTS,
    REMOTE_SLOTS,
> = ThreadCacheStorage::new();

struct Options {
    iterations: usize,
    blocks: usize,
    producers: usize,
}

#[derive(Clone, Copy, Default)]
struct AllocatorSnapshot {
    allocations: usize,
    releases: usize,
    allocated_bytes: usize,
    released_bytes: usize,
}

impl AllocatorSnapshot {
    fn difference(self, previous: Self) -> Self {
        Self {
            allocations: self.allocations.saturating_sub(previous.allocations),
            releases: self.releases.saturating_sub(previous.releases),
            allocated_bytes: self
                .allocated_bytes
                .saturating_sub(previous.allocated_bytes),
            released_bytes: self.released_bytes.saturating_sub(previous.released_bytes),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct CacheSnapshot {
    retained_bytes: Option<usize>,
    hits: usize,
    misses: usize,
    remote_enqueued: usize,
    remote_drained: usize,
    remote_fallback: usize,
    tls_fallback: usize,
}

struct RepeatedResult {
    elapsed: Duration,
    latencies_ns: Vec<u64>,
    upstream: AllocatorSnapshot,
    cache: CacheSnapshot,
}

struct ProducerResult {
    latencies_ns: Vec<u64>,
    invalid_pointer: bool,
}

fn main() {
    let options = match parse_options() {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}");
            exit(2);
        }
    };
    if let Err(error) = run(options) {
        eprintln!("ThreadCache benchmark failed: {error}");
        exit(1);
    }
}

fn parse_options() -> Result<Options, &'static str> {
    let mut iterations = 100_000usize;
    let mut blocks = 128usize;
    let mut producers = PRODUCERS;
    for argument in env::args().skip(1) {
        if argument == "--bench" {
            continue;
        }
        let Some((key, value)) = argument.split_once('=') else {
            return Err("expected --iterations=N, --blocks=N, or --producers=N");
        };
        let parsed = value
            .parse::<usize>()
            .map_err(|_| "benchmark option must be an integer")?;
        match key {
            "--iterations" => iterations = parsed,
            "--blocks" => blocks = parsed,
            "--producers" => producers = parsed,
            _ => return Err("expected --iterations=N, --blocks=N, or --producers=N"),
        }
    }
    if iterations == 0 || blocks <= REMOTE_SLOTS || producers == 0 || producers > blocks {
        return Err(
            "iterations must be positive, blocks must exceed queue capacity, and producer count must fit the block count",
        );
    }
    Ok(Options {
        iterations,
        blocks,
        producers,
    })
}

fn run(options: Options) -> Result<(), String> {
    let class_layout = Layout::from_size_align(64, 16)
        .map_err(|_| String::from("benchmark class layout is invalid"))?;
    let class = ThreadCacheClass::try_new(class_layout)
        .map_err(|error| format!("benchmark class is invalid: {error}"))?;
    let request_layout = Layout::from_size_align(48, 16)
        .map_err(|_| String::from("benchmark request layout is invalid"))?;
    let request = AllocRequest::try_new(request_layout)
        .map_err(|_| String::from("benchmark request is invalid"))?;
    let local = LOCAL_STORAGE
        .try_init_in(&UPSTREAM, [class])
        .map_err(|error| format!("local cache initialization failed: {error}"))?;
    let remote = REMOTE_STORAGE
        .try_init_in(&UPSTREAM, [class])
        .map_err(|error| format!("remote cache initialization failed: {error}"))?;

    let system_result = run_repeated(&UPSTREAM, request, options.iterations)?;
    print_repeated("system", options.iterations, &system_result);
    let local_result = run_repeated(local, request, options.iterations)?;
    print_repeated("thread-cache-local", options.iterations, &local_result);
    let local_flush = local.flush_current_thread();
    println!("case=thread-cache-local flush_blocks={local_flush}");

    run_remote(remote, request, options.blocks, options.producers)?;
    Ok(())
}

fn run_repeated<A: Allocate + Release + Inspect>(
    allocator: &A,
    request: AllocRequest,
    iterations: usize,
) -> Result<RepeatedResult, String> {
    let previous = UPSTREAM.snapshot();
    let mut latencies_ns = Vec::with_capacity(iterations);
    let start = Instant::now();
    for _ in 0..iterations {
        let operation_start = Instant::now();
        let pointer = allocator
            .try_allocate(request)
            .map_err(|error| format!("allocation failed: {error}"))?;
        // SAFETY: Each iteration releases the unique pointer with the exact request it received.
        unsafe { allocator.release(pointer, request) };
        latencies_ns.push(duration_ns(operation_start.elapsed()));
    }
    let elapsed = start.elapsed();
    latencies_ns.sort_unstable();
    Ok(RepeatedResult {
        elapsed,
        latencies_ns,
        upstream: UPSTREAM.snapshot().difference(previous),
        cache: inspect_cache(allocator),
    })
}

fn run_remote(
    cache: &'static RemoteCache,
    request: AllocRequest,
    blocks: usize,
    producers: usize,
) -> Result<(), String> {
    let previous = UPSTREAM.snapshot();
    let mut pointers = Vec::with_capacity(blocks);
    for _ in 0..blocks {
        let pointer = cache
            .try_allocate(request)
            .map_err(|error| format!("owner allocation failed: {error}"))?;
        pointers.push(pointer.as_ptr() as usize);
    }

    let release_start = Instant::now();
    let (mut latencies_ns, invalid_pointer, worker_panicked) = thread::scope(|scope| {
        let chunk_size = blocks.div_ceil(producers);
        let mut workers = Vec::with_capacity(producers);
        for chunk in pointers.chunks(chunk_size) {
            workers.push(scope.spawn(move || {
                let mut result = ProducerResult {
                    latencies_ns: Vec::with_capacity(chunk.len()),
                    invalid_pointer: false,
                };
                for address in chunk {
                    let Some(pointer) = NonNull::new(*address as *mut u8) else {
                        result.invalid_pointer = true;
                        continue;
                    };
                    let operation_start = Instant::now();
                    // SAFETY: The address came from this cache and is released exactly once here.
                    unsafe { cache.release(pointer, request) };
                    result
                        .latencies_ns
                        .push(duration_ns(operation_start.elapsed()));
                }
                result
            }));
        }
        let mut latencies_ns = Vec::with_capacity(blocks);
        let mut invalid_pointer = false;
        let mut worker_panicked = false;
        for worker in workers {
            match worker.join() {
                Ok(result) => {
                    latencies_ns.extend(result.latencies_ns);
                    invalid_pointer |= result.invalid_pointer;
                }
                Err(_) => worker_panicked = true,
            }
        }
        (latencies_ns, invalid_pointer, worker_panicked)
    });
    let release_elapsed = release_start.elapsed();
    if invalid_pointer || worker_panicked {
        return Err(String::from(
            "producer failed to release its assigned blocks",
        ));
    }
    let queued = inspect_cache(cache);
    let flush_blocks = cache.flush_current_thread();
    let drained = inspect_cache(cache);
    let released = UPSTREAM.snapshot().difference(previous);
    latencies_ns.sort_unstable();
    println!(
        "case=thread-cache-remote blocks={blocks} producers={producers} queue_capacity={REMOTE_SLOTS} release_elapsed_ms={:.3} release_ops_per_second={:.0} p50_ns={} p99_ns={} p99_9_ns={} max_ns={} retained_bytes_before_flush={:?} retained_bytes_after_flush={:?} remote_enqueued={} remote_drained={} remote_fallback={} tls_fallback={} upstream_allocations={} upstream_releases={} upstream_allocated_bytes={} upstream_released_bytes={} upstream_live_bytes={} flush_blocks={flush_blocks}",
        as_millis(release_elapsed),
        blocks as f64 / release_elapsed.as_secs_f64(),
        quantile(&latencies_ns, 50, 100).unwrap_or(0),
        quantile(&latencies_ns, 99, 100).unwrap_or(0),
        quantile(&latencies_ns, 999, 1000).unwrap_or(0),
        latencies_ns.last().copied().unwrap_or(0),
        queued.retained_bytes,
        drained.retained_bytes,
        queued.remote_enqueued,
        drained.remote_drained,
        queued.remote_fallback,
        queued.tls_fallback,
        released.allocations,
        released.releases,
        released.allocated_bytes,
        released.released_bytes,
        released
            .allocated_bytes
            .saturating_sub(released.released_bytes),
    );
    Ok(())
}

fn inspect_cache<A: Inspect>(allocator: &A) -> CacheSnapshot {
    let mut nodes = [None; 4];
    let mut counters = [None; 32];
    let Ok(mut output) = InspectOutput::new(&mut nodes, &mut counters) else {
        return CacheSnapshot::default();
    };
    let _ = output.capture(allocator);
    let retained_bytes = output
        .nodes()
        .first()
        .and_then(Option::as_ref)
        .and_then(|node| node.stats().retained_bytes());
    let counter_value = |name: &str| {
        output
            .counters()
            .iter()
            .flatten()
            .find(|counter| counter.name() == name)
            .map_or(0, |counter| counter.value())
    };
    CacheSnapshot {
        retained_bytes,
        hits: counter_value("allocx-cache::hits"),
        misses: counter_value("allocx-cache::misses"),
        remote_enqueued: counter_value("allocx-cache::remote_enqueued"),
        remote_drained: counter_value("allocx-cache::remote_drained"),
        remote_fallback: counter_value("allocx-cache::remote_fallback"),
        tls_fallback: counter_value("allocx-cache::tls_fallback"),
    }
}

fn print_repeated(label: &str, iterations: usize, result: &RepeatedResult) {
    let latencies = &result.latencies_ns;
    let rate = iterations as f64 / result.elapsed.as_secs_f64();
    println!(
        "case={label} operations={iterations} elapsed_ms={:.3} ops_per_second={rate:.0} p50_ns={} p99_ns={} p99_9_ns={} max_ns={} retained_bytes={:?} cache_hits={} cache_misses={} tls_fallback={} upstream_allocations={} upstream_releases={} upstream_allocated_bytes={} upstream_released_bytes={}",
        as_millis(result.elapsed),
        quantile(latencies, 50, 100).unwrap_or(0),
        quantile(latencies, 99, 100).unwrap_or(0),
        quantile(latencies, 999, 1000).unwrap_or(0),
        latencies.last().copied().unwrap_or(0),
        result.cache.retained_bytes,
        result.cache.hits,
        result.cache.misses,
        result.cache.tls_fallback,
        result.upstream.allocations,
        result.upstream.releases,
        result.upstream.allocated_bytes,
        result.upstream.released_bytes,
    );
}

fn quantile(samples: &[u64], numerator: usize, denominator: usize) -> Option<u64> {
    let last_index = samples.len().checked_sub(1)?;
    let index = last_index.checked_mul(numerator)? / denominator;
    samples.get(index).copied()
}

fn duration_ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn as_millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

impl CountingAllocator {
    const fn new() -> Self {
        Self {
            allocations: AtomicUsize::new(0),
            releases: AtomicUsize::new(0),
            allocated_bytes: AtomicUsize::new(0),
            released_bytes: AtomicUsize::new(0),
        }
    }

    fn snapshot(&self) -> AllocatorSnapshot {
        AllocatorSnapshot {
            allocations: self.allocations.load(Ordering::Relaxed),
            releases: self.releases.load(Ordering::Relaxed),
            allocated_bytes: self.allocated_bytes.load(Ordering::Relaxed),
            released_bytes: self.released_bytes.load(Ordering::Relaxed),
        }
    }
}

// SAFETY: The returned system allocation has the requested size and alignment.
unsafe impl Allocate for CountingAllocator {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let layout = request.layout();
        // SAFETY: `layout` comes from a validated nonzero AllocRequest.
        let pointer = unsafe { alloc(*layout) };
        let pointer = NonNull::new(pointer).ok_or_else(AllocError::exhausted)?;
        self.allocations.fetch_add(1, Ordering::Relaxed);
        self.allocated_bytes
            .fetch_add(layout.size(), Ordering::Relaxed);
        Ok(pointer)
    }
}

// SAFETY: Each pointer is returned once with the exact request that created it.
unsafe impl Release for CountingAllocator {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        let layout = request.layout();
        // SAFETY: Core Release requires the exact pointer and request returned by Allocate.
        unsafe { dealloc(pointer.as_ptr(), *layout) };
        self.releases.fetch_add(1, Ordering::Relaxed);
        self.released_bytes
            .fetch_add(layout.size(), Ordering::Relaxed);
    }
}

impl Inspect for CountingAllocator {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let _ = output.push_node(
            "bench::CountingAllocator",
            None,
            parent,
            MemoryStats::default(),
        );
    }
}
