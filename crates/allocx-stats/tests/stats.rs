use std::alloc::Layout;

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput,
    LiveBlock, MemoryStats, Release, ResizeRange, Trim,
};
use allocx_stats::Stats;
use allocx_testkit::{InspectStatsExt, ModelAllocator, ModelConfig};

struct DiagnosticAllocator {
    error: AllocError,
}

// SAFETY: The fixture never returns a pointer or creates a live allocation.
unsafe impl Allocate for DiagnosticAllocator {
    fn try_allocate(&self, _: AllocGoal) -> Result<LiveBlock, AllocError> {
        Err(self.error)
    }
}

// SAFETY: The fixture never returns a pointer that could be released.
unsafe impl Release for DiagnosticAllocator {
    unsafe fn release(&self, _: LiveBlock) {}
}

impl Inspect for DiagnosticAllocator {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        output.push_node(
            "test::DiagnosticAllocator",
            None,
            parent,
            MemoryStats::default(),
        );
    }
}

fn request(size: usize, align: usize) -> AllocRequest {
    let layout =
        Layout::from_size_align(size, align).unwrap_or_else(|_| panic!("valid test layout"));
    AllocRequest::try_new(layout).unwrap_or_else(|_| panic!("nonzero test request"))
}

fn model(region_bytes: usize) -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes,
        max_alignment: 8,
        max_metadata_records: 4,
    })
    .unwrap_or_else(|error| panic!("model fixture creation failed: {error}"))
}

#[test]
fn local_stats_track_live_requests_and_separate_resize_failures() {
    let allocator = Stats::new(model(64));
    let old = request(8, 8);
    let new = request(16, 8);
    let mut pointer = allocator
        .try_allocate(old.exact())
        .unwrap_or_else(|error| panic!("initial allocation failed: {error}"));
    // SAFETY: The allocation covers this uniquely owned byte.
    unsafe { pointer.pointer().as_ptr().write(0xB8) };
    let ranges = [ResizeRange {
        source_offset: 0,
        destination_offset: 0,
        len: 1,
    }];
    // SAFETY: The exact owner and request are forwarded to ModelAllocator.
    unsafe { allocator.try_resize(&mut pointer, new.exact(), &ranges) }
        .unwrap_or_else(|error| panic!("resize failed: {error}"));
    // SAFETY: The resize mapping preserved this initialized byte.
    assert_eq!(unsafe { pointer.pointer().as_ptr().read() }, 0xB8);
    assert_eq!(allocator.inspect_stats().live_requested_bytes(), Some(16));

    let unsupported = request(24, 16);
    // SAFETY: A valid resize request is rejected by the inner allocator due to alignment limits.
    assert!(unsafe { allocator.try_resize(&mut pointer, unsupported.exact(), &ranges) }.is_err());
    assert_eq!(allocator.inspect_stats().live_requested_bytes(), Some(16));

    let mut nodes = [None; 2];
    let mut counters = [None; 3];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    let report = output.capture(&allocator);
    assert_eq!(report.nodes_written(), 2);
    assert_eq!(
        output
            .counters()
            .first()
            .and_then(Option::as_ref)
            .map(|counter| counter.value()),
        Some(1)
    );
    assert_eq!(
        output
            .counters()
            .get(1)
            .and_then(Option::as_ref)
            .map(|counter| counter.value()),
        Some(0)
    );
    // SAFETY: The inner resize failed atomically, so the original post-resize owner remains live.
    unsafe { allocator.release(pointer) };
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn only_failed_allocation_requests_increment_the_core_failure_counter() {
    let allocator = Stats::new(model(8));
    let request = request(8, 8);
    let pointer = allocator
        .try_allocate(request.exact())
        .unwrap_or_else(|error| panic!("first request must fit: {error}"));
    assert!(allocator.try_allocate(request.exact()).is_err());
    let stats = allocator.inspect_stats();
    assert_eq!(stats.live_blocks(), Some(1));
    assert_eq!(stats.failed_requests(), Some(1));
    // SAFETY: The block remains the unique allocation returned by this wrapper.
    unsafe { allocator.release(pointer) };
    let mut allocator = allocator;
    assert!(allocator.try_trim(0).is_ok());
}

#[test]
fn stats_count_distinct_categories_from_each_final_error_summary() {
    let error = AllocError::exhausted()
        .with_prior(AllocError::exhausted())
        .with_prior(AllocError::quota_exceeded());
    let allocator = Stats::new(DiagnosticAllocator { error });
    assert!(allocator.try_allocate(request(8, 8).exact()).is_err());

    let mut nodes = [None; 2];
    let mut counters = [None; 10];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    let report = output.capture(&allocator);
    assert_eq!(report.counters_written(), 10);
    assert!(!report.counters_truncated());
    let read_counter = |name: &str| {
        output
            .counters()
            .iter()
            .flatten()
            .find(|counter| counter.name() == name)
            .map(|counter| counter.value())
    };
    assert_eq!(read_counter("allocx-stats::failed_exhausted"), Some(1));
    assert_eq!(read_counter("allocx-stats::failed_quota_exceeded"), Some(1));
    assert_eq!(read_counter("allocx-stats::failed_backend"), Some(0));
    assert_eq!(
        output
            .nodes()
            .first()
            .and_then(Option::as_ref)
            .and_then(|node| node.stats().failed_requests()),
        Some(1)
    );
}
