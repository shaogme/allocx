use core::{
    alloc::Layout,
    cell::{Cell, UnsafeCell},
    mem::MaybeUninit,
    ptr::NonNull,
};

use allocx_cache::{Cache, CacheClass};
use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, InPlaceResize, Inspect, InspectNodeIndex,
    InspectOutput, LiveBlock, MemoryStats, MemoryStatsParts, Release, ResizeRange,
};
use allocx_quota::{Quota, QuotaLimits};
use allocx_sync::SpinLock;
use allocx_testkit::{
    AllocatorFactory, ConformanceOptions, ConformanceRunner, InspectStatsExt, ModelAllocator,
    ModelConfig,
};

#[repr(align(16))]
struct LeafStorage([MaybeUninit<u8>; 64]);

struct InspectableLeaf {
    storage: UnsafeCell<LeafStorage>,
    live_request: Cell<Option<AllocRequest>>,
}

impl InspectableLeaf {
    fn new() -> Self {
        Self {
            storage: UnsafeCell::new(LeafStorage([const { MaybeUninit::uninit() }; 64])),
            live_request: Cell::new(None),
        }
    }
}

// SAFETY: The leaf returns its single stable range at most once and validates every request bound.
unsafe impl Allocate for InspectableLeaf {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        if request.layout().size() > 64 || request.layout().align() > 16 {
            return Err(AllocError::unsupported_layout());
        }
        if self.live_request.get().is_some() {
            return Err(AllocError::exhausted());
        }
        let pointer = unsafe { (*self.storage.get()).0.as_mut_ptr().cast::<u8>() };
        let pointer = NonNull::new(pointer).ok_or(AllocError::corrupt_state())?;
        self.live_request.set(Some(request));
        {
            // SAFETY: The fresh disjoint allocation meets the exact layout.
            Ok(unsafe { LiveBlock::issue(pointer, goal, goal.request().layout().size()) })
        }
    }
}

// SAFETY: A valid caller supplies the unique pointer and exact request previously returned here.
unsafe impl Release for InspectableLeaf {
    unsafe fn release(&self, current: LiveBlock) {
        let request = current.request();
        let pointer = current.pointer();

        let expected = unsafe { (*self.storage.get()).0.as_mut_ptr().cast::<u8>() };
        if pointer.as_ptr() == expected && self.live_request.get() == Some(request) {
            self.live_request.set(None);
        }
    }
}

impl Inspect for InspectableLeaf {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let request = self.live_request.get();
        output.push_node(
            "quota-test::InspectableLeaf",
            None,
            parent,
            MemoryStats::from_parts(MemoryStatsParts {
                live_requested_bytes: request.map(|request| request.layout().size()),
                live_blocks: Some(usize::from(request.is_some())),
                retained_bytes: Some(64),
                ..MemoryStatsParts::default()
            }),
        );
    }
}

fn request(size: usize, align: usize) -> AllocRequest {
    let layout =
        Layout::from_size_align(size, align).unwrap_or_else(|_| panic!("valid test layout"));
    AllocRequest::try_new(layout).unwrap_or_else(|_| panic!("nonzero test request"))
}

fn model(region_bytes: usize, max_alignment: usize) -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes,
        max_alignment,
        max_metadata_records: 8,
    })
    .unwrap_or_else(|error| panic!("model fixture creation failed: {error}"))
}

struct QuotaFactory;

impl AllocatorFactory for QuotaFactory {
    type Allocator = Quota<ModelAllocator>;

    fn create(&mut self) -> Result<Self::Allocator, AllocError> {
        let inner = ModelAllocator::new(ModelConfig {
            region_bytes: 16_384,
            max_alignment: 256,
            max_metadata_records: 64,
        })
        .map_err(|_| AllocError::metadata_exhausted())?;
        Ok(Quota::new(inner, QuotaLimits::new(16_384, 64)))
    }

    fn supports(&self, layout: Layout) -> bool {
        layout.size() <= 16_384 && layout.align() <= 256
    }
}

#[test]
fn quota_enforces_both_limits_and_reuses_released_budget() {
    let inner = model(64, 8);
    let quota = Quota::new(inner, QuotaLimits::new(24, 2));
    let first = request(8, 8);
    let second = request(16, 8);
    let pointer = quota
        .try_allocate(first.exact())
        .unwrap_or_else(|error| panic!("allocation failed: {error}"));
    let second_pointer = quota
        .try_allocate(second.exact())
        .unwrap_or_else(|error| panic!("allocation failed: {error}"));
    assert_eq!(quota.stats().live_requested_bytes(), 24);
    assert_eq!(
        quota
            .try_allocate(request(1, 1).exact())
            .expect_err("operation must reject this request"),
        AllocError::quota_exceeded()
    );
    // SAFETY: Both blocks are uniquely owned and use the exact requests accepted by quota.
    unsafe {
        quota.release(pointer);
        quota.release(second_pointer);
    }
    assert_eq!(quota.stats().live_blocks(), 0);
    let reused = quota
        .try_allocate(second.exact())
        .unwrap_or_else(|error| panic!("released budget must be reusable: {error}"));
    // SAFETY: This is the unique block returned by quota with `second`.
    unsafe { quota.release(reused) };
}

#[test]
fn inner_failure_and_resize_failure_roll_back_reservations() {
    let inner = model(64, 8);
    let quota = Quota::new(inner, QuotaLimits::new(64, 2));
    let old = request(8, 8);
    let unsupported = request(16, 16);
    let mut pointer = quota
        .try_allocate(old.exact())
        .unwrap_or_else(|error| panic!("allocation failed: {error}"));
    // SAFETY: The exact live block is forwarded; ModelAllocator rejects only the unsupported alignment.
    assert_eq!(
        unsafe { quota.try_resize(&mut pointer, unsupported.exact(), &[]) },
        Err(AllocError::unsupported_layout())
    );
    assert_eq!(quota.stats().live_requested_bytes(), 8);
    let remainder = request(56, 8);
    let second = quota
        .try_allocate(remainder.exact())
        .unwrap_or_else(|error| panic!("resize reservation must roll back: {error}"));
    // SAFETY: Each exact request is released once from the same quota domain.
    unsafe {
        quota.release(pointer);
        quota.release(second);
    }
    assert_eq!(quota.stats(), Default::default());
}

#[test]
fn resize_capabilities_commit_or_reject_the_live_request_budget_transactionally() {
    let quota = Quota::new(model(64, 8), QuotaLimits::new(32, 1));
    let old = request(8, 8);
    let grown = request(24, 8);
    let too_large = request(40, 8);
    let shrunk = request(16, 8);
    let mut pointer = quota
        .try_allocate(old.exact())
        .unwrap_or_else(|error| panic!("initial allocation failed: {error}"));
    // SAFETY: The live block covers one initialized byte and remains uniquely owned.
    unsafe { pointer.pointer().as_ptr().write(0xA7) };
    // SAFETY: Quota reserves the exact net growth before forwarding to the model resize.
    let range = [ResizeRange {
        source_offset: 0,
        destination_offset: 0,
        len: 1,
    }];
    unsafe { quota.try_resize(&mut pointer, grown.exact(), &range) }
        .unwrap_or_else(|error| panic!("growth within quota must succeed: {error}"));
    assert_eq!(quota.stats().live_requested_bytes(), 24);
    // SAFETY: The over-limit growth is rejected before the inner allocation is changed.
    assert_eq!(
        unsafe { quota.try_resize(&mut pointer, too_large.exact(), &range) },
        Err(AllocError::quota_exceeded())
    );
    // SAFETY: Failed resize preserves the initialized byte and the old owner.
    assert_eq!(unsafe { pointer.pointer().as_ptr().read() }, 0xA7);
    // SAFETY: A shrink updates quota accounting only after inner resize succeeds.
    unsafe { quota.try_resize(&mut pointer, shrunk.exact(), &range) }
        .unwrap_or_else(|error| panic!("shrink must commit: {error}"));
    assert_eq!(quota.stats().live_requested_bytes(), 16);
    // SAFETY: The resulting pointer is uniquely owned with the new request.
    unsafe { quota.release(pointer) };

    let old = request(8, 8);
    let grown = request(16, 8);
    let mut pointer = quota
        .try_allocate(old.exact())
        .unwrap_or_else(|error| panic!("released quota must be available: {error}"));
    let address = pointer.pointer();
    // SAFETY: In-place growth is within quota and delegates the exact live owner.
    unsafe { quota.try_resize_in_place(&mut pointer, grown.exact()) }
        .unwrap_or_else(|error| panic!("in-place growth must succeed: {error}"));
    assert_eq!(quota.stats().live_requested_bytes(), 16);
    // SAFETY: In-place resize preserves the address and updates the original block's request.
    assert_eq!(address, pointer.pointer());
    unsafe { quota.release(pointer) };
}

#[test]
fn inspect_reports_quota_cache_lock_and_leaf_as_separate_nodes() {
    let class = CacheClass::try_new(
        Layout::from_size_align(16, 8).unwrap_or_else(|_| panic!("valid class layout")),
    )
    .unwrap_or_else(|_| panic!("cache class must be valid"));
    let cache = Cache::<_, 1, 1>::try_new_in(SpinLock::new(InspectableLeaf::new()), [class])
        .unwrap_or_else(|_| panic!("cache class table must be valid"));
    let quota = Quota::new(cache, QuotaLimits::new(32, 2));
    let client_request = request(8, 8);
    let pointer = quota
        .try_allocate(client_request.exact())
        .unwrap_or_else(|error| panic!("allocation failed: {error}"));
    let mut nodes = [None; 4];
    let mut counters = [None; 5];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    let report = output.capture(&quota);
    assert_eq!(report.nodes_written(), 4);
    assert!(!report.nodes_truncated());
    assert!(!report.counters_truncated());
    assert_eq!(output.nodes().len(), 4);
    let expected = [
        "allocx-quota::Quota",
        "allocx-cache::Cache",
        "allocx-sync::SpinLock",
        "quota-test::InspectableLeaf",
    ];
    for (index, component) in expected.iter().enumerate() {
        assert_eq!(
            output
                .nodes()
                .get(index)
                .and_then(Option::as_ref)
                .map(|node| node.component()),
            Some(*component)
        );
        let expected_parent = index.checked_sub(1);
        assert_eq!(
            output
                .nodes()
                .get(index)
                .and_then(Option::as_ref)
                .and_then(|node| node.parent())
                .map(InspectNodeIndex::as_usize),
            expected_parent
        );
        assert_eq!(
            output
                .nodes()
                .get(index)
                .and_then(Option::as_ref)
                .and_then(|node| node.instance_index()),
            None
        );
    }
    assert_eq!(
        output
            .nodes()
            .first()
            .and_then(Option::as_ref)
            .and_then(|node| node.stats().live_requested_bytes()),
        Some(8)
    );
    assert_eq!(
        output
            .nodes()
            .get(3)
            .and_then(Option::as_ref)
            .and_then(|node| node.stats().live_requested_bytes()),
        Some(16)
    );
    // SAFETY: This is the unique block returned by the inspected quota tree with the original request.
    unsafe { quota.release(pointer) };
    assert_eq!(quota.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn maximum_limits_handle_near_layout_max_without_wrapping() {
    let quota = Quota::new(model(64, 8), QuotaLimits::new(usize::MAX, usize::MAX));
    let request = request(isize::MAX as usize, 1);
    assert_eq!(
        quota
            .try_allocate(request.exact())
            .expect_err("operation must reject this request"),
        AllocError::unsupported_layout()
    );
    assert_eq!(quota.stats().live_requested_bytes(), 0);
    assert_eq!(quota.stats().live_blocks(), 0);
}

#[test]
fn passes_allocx_testkit_allocation_and_release_conformance() {
    let options = ConformanceOptions {
        seed: 0x0000_A07A,
        steps: 128,
        max_live_blocks: 8,
        max_request_size: 96,
        max_alignment: 64,
    };
    let mut runner = ConformanceRunner::new(QuotaFactory, options);
    let report = runner.run();
    assert_eq!(report.cases_run, report.cases_passed);
    assert!(report.failures.is_empty());
    assert!(report.skipped_cases.is_empty());
}
