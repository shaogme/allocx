#![cfg(feature = "thread-local")]

use std::{
    alloc::{Layout, alloc, dealloc},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    thread,
};

use allocx_cache::{ThreadCache, ThreadCacheClass, ThreadCacheStorage};
use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
    Release,
};
use allocx_stats::Stats;
use core::ptr::NonNull;

struct TrackingAllocator {
    allocations: AtomicUsize,
    releases: AtomicUsize,
    last_size: AtomicUsize,
    last_align: AtomicUsize,
    fail_next: AtomicBool,
}

struct SendBlock(NonNull<u8>);

// SAFETY: The test transfers exclusive ownership of the block through a thread join.
unsafe impl Send for SendBlock {}

impl SendBlock {
    fn release(self, cache: &'static ThreadCache<TrackingAllocator, 1, 1>, request: AllocRequest) {
        // SAFETY: This wrapper exclusively owns the transferred block and preserves its request.
        unsafe { cache.release(self.0, request) };
    }
}

impl TrackingAllocator {
    const fn new() -> Self {
        Self {
            allocations: AtomicUsize::new(0),
            releases: AtomicUsize::new(0),
            last_size: AtomicUsize::new(0),
            last_align: AtomicUsize::new(0),
            fail_next: AtomicBool::new(false),
        }
    }
}

// SAFETY: The test allocator delegates each exact request to the host allocator and tracks no
// per-block metadata; successful pointers remain live until the matching release.
unsafe impl Allocate for TrackingAllocator {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.allocations.fetch_add(1, Ordering::Relaxed);
        self.last_size
            .store(request.layout().size(), Ordering::Relaxed);
        self.last_align
            .store(request.layout().align(), Ordering::Relaxed);
        if self.fail_next.swap(false, Ordering::Relaxed) {
            return Err(AllocError::exhausted());
        }
        // SAFETY: `request` is a non-zero valid layout and successful blocks are released exactly once.
        NonNull::new(unsafe { alloc(*request.layout()) }).ok_or_else(AllocError::exhausted)
    }
}

// SAFETY: Each pointer is returned to the host allocator with the exact request that created it.
unsafe impl Release for TrackingAllocator {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        self.releases.fetch_add(1, Ordering::Relaxed);
        // SAFETY: The caller supplies the live pointer and exact request for this allocation domain.
        unsafe { dealloc(pointer.as_ptr(), *request.layout()) };
    }
}

impl Inspect for TrackingAllocator {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        output.push_node(
            "test::TrackingAllocator",
            None,
            parent,
            MemoryStats::default(),
        );
    }
}

fn layout(size: usize, align: usize) -> Layout {
    Layout::from_size_align(size, align).unwrap_or_else(|_| panic!("valid test layout"))
}

fn request(size: usize, align: usize) -> AllocRequest {
    AllocRequest::try_new(layout(size, align)).unwrap_or_else(|_| panic!("non-zero test request"))
}

fn class(size: usize, align: usize) -> ThreadCacheClass {
    ThreadCacheClass::try_new(layout(size, align))
        .unwrap_or_else(|_| panic!("valid thread-cache class"))
}

#[test]
fn class_header_layout_is_reused_and_current_context_flushes() {
    static UPSTREAM: TrackingAllocator = TrackingAllocator::new();
    static STORAGE: ThreadCacheStorage<TrackingAllocator, 1, 1> = ThreadCacheStorage::new();
    let class = class(64, 64);
    let cache = STORAGE
        .try_init_in(&UPSTREAM, [class])
        .unwrap_or_else(|_| panic!("static cache storage must initialize"));
    let client = request(24, 16);
    let first = cache
        .try_allocate(client)
        .unwrap_or_else(|error| panic!("class miss must allocate: {error}"));
    assert_eq!(first.as_ptr() as usize % 64, 0);
    assert_eq!(
        UPSTREAM.last_size.load(Ordering::Relaxed),
        class.storage_request().layout().size()
    );
    // SAFETY: The allocation is uniquely owned and the exact client request is supplied.
    unsafe { cache.release(first, client) };
    assert_eq!(cache.cached_blocks_current_thread(), 1);

    let reused = cache
        .try_allocate(client)
        .unwrap_or_else(|error| panic!("cached class block must be reused: {error}"));
    assert_eq!(reused, first);
    // SAFETY: The reused allocation is uniquely owned under the same client request.
    unsafe { cache.release(reused, client) };
    assert_eq!(cache.flush_current_thread(), 1);
    assert_eq!(cache.cached_blocks_current_thread(), 0);
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 1);
}

#[test]
fn unmatched_layouts_pass_through_without_creating_tls_state() {
    static UPSTREAM: TrackingAllocator = TrackingAllocator::new();
    static STORAGE: ThreadCacheStorage<TrackingAllocator, 1, 1> = ThreadCacheStorage::new();
    let cache = STORAGE
        .try_init_in(&UPSTREAM, [class(16, 8)])
        .unwrap_or_else(|_| panic!("static cache storage must initialize"));
    let client = request(96, 32);
    let pointer = cache
        .try_allocate(client)
        .unwrap_or_else(|error| panic!("unmatched request must pass through: {error}"));
    assert_eq!(UPSTREAM.last_size.load(Ordering::Relaxed), 96);
    assert_eq!(UPSTREAM.last_align.load(Ordering::Relaxed), 32);
    // SAFETY: The unmatched request was forwarded unchanged to the upstream allocator.
    unsafe { cache.release(pointer, client) };
    assert_eq!(UPSTREAM.allocations.load(Ordering::Relaxed), 1);
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 1);
}

#[test]
fn full_local_slots_return_extra_releases_upstream() {
    static UPSTREAM: TrackingAllocator = TrackingAllocator::new();
    static STORAGE: ThreadCacheStorage<TrackingAllocator, 1, 1> = ThreadCacheStorage::new();
    let cache = STORAGE
        .try_init_in(&UPSTREAM, [class(16, 8)])
        .unwrap_or_else(|_| panic!("static cache storage must initialize"));
    let client = request(8, 8);
    let first = cache
        .try_allocate(client)
        .unwrap_or_else(|error| panic!("first allocation failed: {error}"));
    let second = cache
        .try_allocate(client)
        .unwrap_or_else(|error| panic!("second allocation failed: {error}"));
    // SAFETY: Each allocation is uniquely owned with the same exact client request.
    unsafe { cache.release(first, client) };
    // SAFETY: The single local slot is full, so this release must go directly upstream.
    unsafe { cache.release(second, client) };
    assert_eq!(cache.cached_blocks_current_thread(), 1);
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 1);

    let reused = cache
        .try_allocate(client)
        .unwrap_or_else(|error| panic!("cached block must be reused: {error}"));
    assert_eq!(reused, first);
    // SAFETY: The reused allocation is uniquely owned under the original request.
    unsafe { cache.release(reused, client) };
    assert_eq!(cache.flush_current_thread(), 1);
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 2);
}

#[test]
fn tls_state_failure_falls_back_to_headered_upstream_storage() {
    static UPSTREAM: TrackingAllocator = TrackingAllocator::new();
    static STORAGE: ThreadCacheStorage<TrackingAllocator, 1, 1> = ThreadCacheStorage::new();
    UPSTREAM.fail_next.store(true, Ordering::Relaxed);
    let cache = STORAGE
        .try_init_in(&UPSTREAM, [class(16, 8)])
        .unwrap_or_else(|_| panic!("static cache storage must initialize"));
    let client = request(8, 8);
    let pointer = cache
        .try_allocate(client)
        .unwrap_or_else(|error| panic!("upstream fallback must allocate: {error}"));
    assert_eq!(UPSTREAM.allocations.load(Ordering::Relaxed), 2);
    // SAFETY: TLS state initialization failed, so the class block remains owned by upstream.
    unsafe { cache.release(pointer, client) };
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 1);
    assert_eq!(cache.cached_blocks_current_thread(), 0);
}

#[test]
fn stats_preserve_thread_cache_counters_and_report_inspect_truncation() {
    static UPSTREAM: TrackingAllocator = TrackingAllocator::new();
    static STORAGE: ThreadCacheStorage<TrackingAllocator, 1, 1> = ThreadCacheStorage::new();
    let class = class(16, 8);
    let cache = STORAGE
        .try_init_in(&UPSTREAM, [class])
        .unwrap_or_else(|_| panic!("static cache storage must initialize"));
    let allocator = Stats::new(cache);
    let client = request(8, 8);
    let first = allocator
        .try_allocate(client)
        .unwrap_or_else(|error| panic!("cache miss must allocate: {error}"));
    // SAFETY: The allocation is uniquely owned by Stats and released with its exact request.
    unsafe { allocator.release(first, client) };
    let reused = allocator
        .try_allocate(client)
        .unwrap_or_else(|error| panic!("cached class block must be reused: {error}"));
    // SAFETY: The reused allocation is uniquely owned by Stats and released with its exact request.
    unsafe { allocator.release(reused, client) };

    let mut nodes = [None; 3];
    let mut counters = [None; 32];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    let report = output.capture(&allocator);
    assert_eq!(report.nodes_written(), 3);
    assert!(!report.nodes_truncated());
    assert!(!report.counters_truncated());

    let cache_node = output
        .nodes()
        .get(1)
        .and_then(Option::as_ref)
        .unwrap_or_else(|| panic!("ThreadCache node must be present"));
    assert_eq!(
        cache_node.stats().retained_bytes(),
        Some(class.storage_request().layout().size())
    );
    let find_counter = |name: &str| {
        output
            .counters()
            .iter()
            .flatten()
            .find(|counter| counter.name() == name)
            .copied()
    };
    let cached_blocks = find_counter("allocx-cache::cached_blocks");
    assert_eq!(cached_blocks.map(|counter| counter.value()), Some(1));
    assert_eq!(
        cached_blocks.map(|counter| counter.instance_index()),
        Some(Some(0))
    );
    assert_eq!(
        find_counter("allocx-cache::hits").map(|counter| counter.value()),
        Some(1)
    );
    assert_eq!(
        find_counter("allocx-cache::misses").map(|counter| counter.value()),
        Some(1)
    );
    assert_eq!(
        find_counter("allocx-cache::tls_fallback").map(|counter| counter.value()),
        Some(0)
    );
    #[cfg(feature = "remote-free")]
    {
        for name in [
            "allocx-cache::remote_enqueued",
            "allocx-cache::remote_drained",
            "allocx-cache::remote_fallback",
        ] {
            let counter = find_counter(name);
            assert_eq!(counter.map(|counter| counter.value()), Some(0));
            assert_eq!(
                counter.map(|counter| counter.instance_index()),
                Some(Some(0))
            );
        }
        assert_eq!(
            find_counter("allocx-cache::owner_close_waits").map(|counter| counter.value()),
            Some(0)
        );
    }
    assert_eq!(
        output
            .nodes()
            .first()
            .and_then(Option::as_ref)
            .map(|node| node.stats().counters_saturated()),
        Some(false)
    );

    let mut short_nodes = [None; 1];
    let mut short_counters = [None; 0];
    let mut short_output = InspectOutput::new(&mut short_nodes, &mut short_counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    let truncated = short_output.capture(&allocator);
    assert!(truncated.nodes_truncated());
    assert!(truncated.counters_truncated());
}

#[test]
fn thread_exit_flushes_every_cached_block_and_tls_state() {
    static UPSTREAM: TrackingAllocator = TrackingAllocator::new();
    static STORAGE: ThreadCacheStorage<TrackingAllocator, 1, 1> = ThreadCacheStorage::new();
    let cache = STORAGE
        .try_init_in(&UPSTREAM, [class(16, 8)])
        .unwrap_or_else(|_| panic!("static cache storage must initialize"));
    let client = request(8, 8);
    let retained = thread::spawn(move || {
        let pointer = cache
            .try_allocate(client)
            .unwrap_or_else(|error| panic!("worker allocation failed: {error}"));
        // SAFETY: The worker uniquely owns this block and supplies its exact client request.
        unsafe { cache.release(pointer, client) };
        cache.cached_blocks_current_thread()
    })
    .join()
    .unwrap_or_else(|_| panic!("worker must exit normally"));
    assert_eq!(retained, 1);
    assert_eq!(UPSTREAM.allocations.load(Ordering::Relaxed), 2);
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 2);
}

#[test]
fn cross_thread_release_does_not_initialize_a_second_tls_state() {
    static UPSTREAM: TrackingAllocator = TrackingAllocator::new();
    static STORAGE: ThreadCacheStorage<TrackingAllocator, 1, 1> = ThreadCacheStorage::new();
    let cache: &'static ThreadCache<TrackingAllocator, 1, 1> = STORAGE
        .try_init_in(&UPSTREAM, [class(16, 8)])
        .unwrap_or_else(|_| panic!("static cache storage must initialize"));
    let client = request(8, 8);
    let block = thread::spawn(move || {
        let pointer = cache
            .try_allocate(client)
            .unwrap_or_else(|error| panic!("worker allocation failed: {error}"));
        SendBlock(pointer)
    })
    .join()
    .unwrap_or_else(|_| panic!("allocation worker must exit normally"));
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 1);

    thread::spawn(move || {
        block.release(cache, client);
    })
    .join()
    .unwrap_or_else(|_| panic!("release worker must exit normally"));
    assert_eq!(UPSTREAM.allocations.load(Ordering::Relaxed), 2);
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 2);
}
