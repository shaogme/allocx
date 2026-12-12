use core::{
    alloc::Layout,
    mem::{MaybeUninit, size_of},
    ptr::NonNull,
};

use allocx::{
    buddy::{Buddy, BuddyOptions},
    buffer::BufferSource,
    classes::{InspectableRelease, SizeClass, SizeClasses},
    core::{
        AllocError, AllocRequest, Allocate, BackendDomain, Inspect, InspectNode, InspectNodeIndex,
        InspectOutput, MemoryStats, Release,
    },
    quota::{Quota, QuotaLimits},
    route::{Fallback, FallbackPolicy},
    slab::{Slab, SlabOptions},
    stats::Stats,
    sync::SpinLock,
};
use std::{boxed::Box, hint::black_box, thread, time::Instant, vec::Vec};

const ROOT_BYTES: usize = 1 << 16;
const ROOT_ORDER: u32 = 16;
const MIN_ORDER: u32 = 4;
const SLAB_BYTES: usize = 1 << 12;
const SLOT_BYTES: usize = 64;
const REQUEST_BYTES: usize = 24;
const REQUEST_ALIGN: usize = 16;
const ITERATIONS: usize = 100_000;
const THREADS: usize = 4;
const THREAD_ITERATIONS: usize = 20_000;

#[repr(align(65536))]
struct AlignedBuffer<const N: usize>([MaybeUninit<u8>; N]);

struct RunSummary {
    samples: Vec<u128>,
    elapsed_ns: u128,
    pairs: usize,
}

struct CompositionMemory {
    requested_bytes: Option<usize>,
    slab_retained_bytes: Option<usize>,
    buddy_retained_bytes: Option<usize>,
}

struct FailingAllocator {
    error: AllocError,
}

// SAFETY: This benchmark fixture always fails and never creates a live block.
unsafe impl Allocate for FailingAllocator {
    fn try_allocate(&self, _request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        Err(self.error)
    }
}

// SAFETY: The fixture never returns a pointer that could be released.
unsafe impl Release for FailingAllocator {
    unsafe fn release(&self, _pointer: NonNull<u8>, _request: AllocRequest) {}
}

impl Inspect for FailingAllocator {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        output.push_node(
            "benchmark::FailingAllocator",
            None,
            parent,
            MemoryStats::default(),
        );
    }
}

fn request(size: usize, alignment: usize) -> AllocRequest {
    let layout = Layout::from_size_align(size, alignment)
        .unwrap_or_else(|_| panic!("benchmark layout must be valid"));
    AllocRequest::try_new(layout).unwrap_or_else(|_| panic!("benchmark request must be non-zero"))
}

fn create_buddy<const N: usize>(buffer: &mut AlignedBuffer<N>) -> Buddy<BufferSource<'_>> {
    Buddy::try_new_in(
        BufferSource::new(&mut buffer.0),
        BuddyOptions {
            root_order: ROOT_ORDER,
            min_order: MIN_ORDER,
        },
    )
    .unwrap_or_else(|error| panic!("buddy setup failed: {}", error.alloc_error()))
}

fn create_slab(upstream: Buddy<BufferSource<'_>>) -> Slab<Buddy<BufferSource<'_>>> {
    Slab::try_new_in(
        upstream,
        SlabOptions {
            slot_size: SLOT_BYTES,
            slot_align: REQUEST_ALIGN,
            slab_size: SLAB_BYTES,
        },
    )
    .unwrap_or_else(|error| panic!("slab setup failed: {}", error.alloc_error()))
}

fn measure_pairs<A: Allocate + Release>(
    allocator: &A,
    allocation: AllocRequest,
    pairs: usize,
) -> RunSummary {
    let mut samples = Vec::with_capacity(pairs);
    let start = Instant::now();
    for _ in 0..pairs {
        let pair_start = Instant::now();
        let pointer = allocator
            .try_allocate(allocation)
            .unwrap_or_else(|error| panic!("benchmark allocation failed: {error}"));
        // SAFETY: This is the unique live block returned for `allocation` by this same allocator.
        unsafe { allocator.release(pointer, allocation) };
        samples.push(black_box(pair_start.elapsed().as_nanos()));
    }
    RunSummary {
        samples,
        elapsed_ns: start.elapsed().as_nanos(),
        pairs,
    }
}

fn percentile(samples: &[u128], numerator: usize, denominator: usize) -> u128 {
    let index = samples
        .len()
        .saturating_mul(numerator)
        .div_ceil(denominator)
        .saturating_sub(1);
    samples.get(index).copied().unwrap_or(0)
}

fn report(label: &str, mut summary: RunSummary) {
    summary.samples.sort_unstable();
    let p50 = percentile(&summary.samples, 50, 100);
    let p99 = percentile(&summary.samples, 99, 100);
    let elapsed = summary.elapsed_ns.max(1);
    let pairs_per_second = (summary.pairs as u128 * 1_000_000_000) / elapsed;
    println!("{label}: pairs/s={pairs_per_second} p50_ns={p50} p99_ns={p99}");
}

fn measure_failed_fallback(allocation: AllocRequest) {
    // SAFETY: The fixtures never create live blocks, so their allocation domains cannot overlap.
    let fallback = unsafe {
        Fallback::new(
            FailingAllocator {
                error: AllocError::exhausted(),
            },
            FailingAllocator {
                error: AllocError::backend(BackendDomain::POSIX_ERRNO, 12),
            },
            FallbackPolicy::default(),
        )
    };
    let start = Instant::now();
    for _ in 0..ITERATIONS {
        match fallback.try_allocate(allocation) {
            Err(error) => {
                black_box(error);
            }
            Ok(pointer) => {
                // SAFETY: Any unexpected successful allocation is returned through this route.
                unsafe { fallback.release(pointer, allocation) };
            }
        }
    }
    let elapsed_ns = start.elapsed().as_nanos().max(1);
    let errors_per_second = ITERATIONS as u128 * 1_000_000_000 / elapsed_ns;
    println!(
        "fallback_failure: errors/s={errors_per_second} ns/error={} error_size_bytes={} retries={} secondary_failures={}",
        elapsed_ns / ITERATIONS as u128,
        size_of::<AllocError>(),
        fallback.diagnostics().retry_exhausted(),
        fallback.diagnostics().secondary_failures(),
    );
}

fn measure_failed_stats(allocation: AllocRequest) {
    let stats = Stats::new(FailingAllocator {
        error: AllocError::exhausted().with_prior(AllocError::quota_exceeded()),
    });
    let start = Instant::now();
    for _ in 0..ITERATIONS {
        match stats.try_allocate(allocation) {
            Err(error) => {
                black_box(error);
            }
            Ok(pointer) => {
                // SAFETY: Any unexpected successful allocation is returned through this wrapper.
                unsafe { stats.release(pointer, allocation) };
            }
        }
    }
    let elapsed_ns = start.elapsed().as_nanos().max(1);
    let errors_per_second = ITERATIONS as u128 * 1_000_000_000 / elapsed_ns;
    let mut nodes = [None; 2];
    let mut counters = [None; 10];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("benchmark inspect buffers must be empty"));
    output.capture(&stats);
    let read_counter = |name: &str| {
        output
            .counters()
            .iter()
            .flatten()
            .find(|counter| counter.name() == name)
            .map(|counter| counter.value())
    };
    println!(
        "stats_failure: errors/s={errors_per_second} ns/error={} failed_exhausted={} failed_quota_exceeded={}",
        elapsed_ns / ITERATIONS as u128,
        read_counter("allocx-stats::failed_exhausted").unwrap_or(0),
        read_counter("allocx-stats::failed_quota_exceeded").unwrap_or(0),
    );
}

fn run_scan_workloads(allocation: AllocRequest) {
    let mut storage = Box::new(AlignedBuffer([const { MaybeUninit::uninit() }; ROOT_BYTES]));
    let allocator = create_buddy(&mut storage);
    let block_count = ROOT_BYTES / (1 << MIN_ORDER);
    let mut blocks = Vec::with_capacity(block_count);
    for _ in 0..block_count {
        blocks.push(
            allocator
                .try_allocate(request(1 << MIN_ORDER, 1 << MIN_ORDER))
                .unwrap_or_else(|error| panic!("buddy scan setup failed: {error}")),
        );
    }
    blocks.sort_unstable_by_key(|pointer| pointer.as_ptr() as usize);
    for pointer in blocks.iter().step_by(2) {
        // SAFETY: The sorted even-order blocks are unique live minimum-order allocations.
        unsafe { allocator.release(*pointer, request(1 << MIN_ORDER, 1 << MIN_ORDER)) };
    }
    let target = blocks
        .get(1)
        .copied()
        .unwrap_or_else(|| panic!("buddy scan target must exist"));
    let start = Instant::now();
    // SAFETY: The target is the unique live block at index one, with its original request.
    unsafe { allocator.release(target, request(1 << MIN_ORDER, 1 << MIN_ORDER)) };
    let elapsed = start.elapsed().as_nanos();
    let expected_scan = block_count / 2;
    println!("buddy_free_list_scan: nodes_scanned={expected_scan} elapsed_ns={elapsed}");

    let mut slab_storage = Box::new(AlignedBuffer([const { MaybeUninit::uninit() }; ROOT_BYTES]));
    let slab = create_slab(create_buddy(&mut slab_storage));
    let slots_per_page = slab.slot_capacity_per_page();
    let page_count = ROOT_BYTES / SLAB_BYTES;
    let allocation_count = slots_per_page * page_count;
    let mut slots = Vec::with_capacity(allocation_count);
    for _ in 0..allocation_count {
        slots.push(
            slab.try_allocate(allocation)
                .unwrap_or_else(|error| panic!("slab scan setup failed: {error}")),
        );
    }
    let freed = slots
        .get(slots_per_page.saturating_sub(1))
        .copied()
        .unwrap_or_else(|| panic!("slab scan target must exist"));
    // SAFETY: `freed` is the final live slot in the first page and uses `allocation`.
    unsafe { slab.release(freed, allocation) };
    let start = Instant::now();
    let reused = slab
        .try_allocate(allocation)
        .unwrap_or_else(|error| panic!("slab scan allocation failed: {error}"));
    let elapsed = start.elapsed().as_nanos();
    println!(
        "slab_page_bitmap_scan: pages_scanned={page_count} bitmap_bits_read={} elapsed_ns={elapsed}",
        slots_per_page * page_count
    );
    // SAFETY: The replacement is the unique live allocation created in the scan above.
    unsafe { slab.release(reused, allocation) };
    for pointer in slots {
        // SAFETY: Every stored slot remains live except the one just reallocated at the same address.
        if pointer != freed {
            unsafe { slab.release(pointer, allocation) };
        }
    }
}

fn inspect_memory<A: Inspect>(allocator: &A) -> CompositionMemory {
    let mut nodes = [None::<InspectNode>; 8];
    let mut counters = [None; 4];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("benchmark inspect buffers must be empty"));
    output.capture(allocator);
    let requested = output
        .nodes()
        .iter()
        .filter_map(Option::as_ref)
        .find(|node| node.component() == "allocx-quota::Quota")
        .and_then(|node| node.stats().live_requested_bytes());
    let slab_retained = output
        .nodes()
        .iter()
        .filter_map(Option::as_ref)
        .find(|node| node.component() == "allocx-slab::Slab")
        .and_then(|node| node.stats().retained_bytes());
    let buddy_retained = output
        .nodes()
        .iter()
        .filter_map(Option::as_ref)
        .find(|node| node.component() == "allocx-buddy::Buddy")
        .and_then(|node| node.stats().retained_bytes());
    CompositionMemory {
        requested_bytes: requested,
        slab_retained_bytes: slab_retained,
        buddy_retained_bytes: buddy_retained,
    }
}

fn concurrent_pairs<A: Allocate + Release + Sync>(
    allocator: &A,
    allocation: AllocRequest,
) -> RunSummary {
    let total_start = Instant::now();
    let samples = thread::scope(|scope| {
        let mut handles = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            handles.push(scope.spawn(|| {
                let mut samples = Vec::with_capacity(THREAD_ITERATIONS);
                for _ in 0..THREAD_ITERATIONS {
                    let pair_start = Instant::now();
                    let pointer = allocator
                        .try_allocate(allocation)
                        .unwrap_or_else(|error| panic!("locked allocation failed: {error}"));
                    // SAFETY: The lock returned this unique live block for the exact request.
                    unsafe { allocator.release(pointer, allocation) };
                    samples.push(black_box(pair_start.elapsed().as_nanos()));
                }
                samples
            }));
        }
        let mut all_samples = Vec::with_capacity(THREADS * THREAD_ITERATIONS);
        for handle in handles {
            match handle.join() {
                Ok(samples) => all_samples.extend(samples),
                Err(_) => panic!("a benchmark worker panicked"),
            }
        }
        all_samples
    });
    RunSummary {
        samples,
        elapsed_ns: total_start.elapsed().as_nanos(),
        pairs: THREADS * THREAD_ITERATIONS,
    }
}

fn main() {
    let allocation = request(REQUEST_BYTES, REQUEST_ALIGN);
    measure_failed_fallback(allocation);
    measure_failed_stats(allocation);

    let mut buddy_storage = Box::new(AlignedBuffer([const { MaybeUninit::uninit() }; ROOT_BYTES]));
    let buddy = create_buddy(&mut buddy_storage);
    report("buddy", measure_pairs(&buddy, allocation, ITERATIONS));

    let mut slab_storage = Box::new(AlignedBuffer([const { MaybeUninit::uninit() }; ROOT_BYTES]));
    let slab = create_slab(create_buddy(&mut slab_storage));
    report("slab", measure_pairs(&slab, allocation, ITERATIONS));
    println!(
        "slab_layout: page_bytes={} slot_bytes={} slots_per_page={} metadata_and_padding_bytes={}",
        SLAB_BYTES,
        SLOT_BYTES,
        slab.slot_capacity_per_page(),
        SLAB_BYTES - slab.slot_capacity_per_page() * SLOT_BYTES
    );

    let mut primary_storage =
        Box::new(AlignedBuffer([const { MaybeUninit::uninit() }; ROOT_BYTES]));
    let mut secondary_storage =
        Box::new(AlignedBuffer([const { MaybeUninit::uninit() }; ROOT_BYTES]));
    // SAFETY: These buddy allocators own independently aligned caller buffers.
    let fallback = unsafe {
        Fallback::new(
            create_buddy(&mut primary_storage),
            create_buddy(&mut secondary_storage),
            FallbackPolicy::default(),
        )
    };
    report("fallback", measure_pairs(&fallback, allocation, ITERATIONS));

    let mut routed_storage = Box::new(AlignedBuffer([const { MaybeUninit::uninit() }; ROOT_BYTES]));
    let mut large_storage = Box::new(AlignedBuffer([const { MaybeUninit::uninit() }; ROOT_BYTES]));
    let mut slab = create_slab(create_buddy(&mut routed_storage));
    let mut large = create_buddy(&mut large_storage);
    // SAFETY: The class slab and large-object buddy own separate caller buffers.
    let classes = unsafe {
        SizeClasses::try_new(
            [SizeClass {
                slot_size: SLOT_BYTES,
                slot_align: REQUEST_ALIGN,
                allocator: &mut slab as &mut (dyn InspectableRelease + Send),
            }],
            &mut large as &mut (dyn InspectableRelease + Send),
        )
    }
    .unwrap_or_else(|_| panic!("benchmark class table must be valid"));
    let quota = Quota::new(classes, QuotaLimits::new(usize::MAX, usize::MAX));
    let lock = SpinLock::new(quota);
    report(
        "classes_quota_spinlock",
        measure_pairs(&lock, allocation, ITERATIONS),
    );

    let mut live = Vec::with_capacity(32);
    for _ in 0..32 {
        live.push(
            lock.try_allocate(allocation)
                .unwrap_or_else(|error| panic!("live measurement allocation failed: {error}")),
        );
    }
    let memory = inspect_memory(&lock);
    println!(
        "composition_live: requested_bytes={:?} slab_page_bytes={:?} buddy_extent_bytes={:?}",
        memory.requested_bytes, memory.slab_retained_bytes, memory.buddy_retained_bytes
    );
    for pointer in live {
        // SAFETY: Each pointer is a unique block created through this exact route and request.
        unsafe { lock.release(pointer, allocation) };
    }
    report(
        "classes_quota_spinlock_4_threads",
        concurrent_pairs(&lock, allocation),
    );

    run_scan_workloads(allocation);
}
