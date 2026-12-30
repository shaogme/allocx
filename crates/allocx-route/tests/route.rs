use std::{alloc::Layout, slice::from_raw_parts};

use allocx_core::{
    AllocError, AllocErrorKind, AllocGoal, AllocRequest, Allocate, BackendDomain, ErrorFlags,
    InPlaceResize, Inspect, InspectOutput, LiveBlock, Release, ResizeRange,
};
use allocx_quota::{Quota, QuotaLimits};
use allocx_route::{ByLayout, Fallback, FallbackPolicy, LayoutBounds};
use allocx_testkit::{
    AllocatorFactory, ConformanceOptions, ConformanceRunner, GrantRecorder, ModelAllocator,
    ModelConfig,
};

type ConformanceByLayout = ByLayout<ModelAllocator, ModelAllocator>;
type ConformanceFallback = Fallback<ModelAllocator, ModelAllocator>;

struct ByLayoutFactory;

struct FallbackFactory;

struct FailingAllocator {
    error: AllocError,
}

// SAFETY: This fixture never returns a pointer, so it cannot violate allocation guarantees.
unsafe impl Allocate for FailingAllocator {
    fn try_allocate(&self, _: AllocGoal) -> Result<LiveBlock, AllocError> {
        Err(self.error)
    }
}

// SAFETY: The fixture never creates a live block that could be released.
unsafe impl Release for FailingAllocator {
    unsafe fn release(&self, _: LiveBlock) {}
}

impl AllocatorFactory for ByLayoutFactory {
    type Allocator = ConformanceByLayout;

    fn create(&mut self) -> Result<Self::Allocator, AllocError> {
        let bounds = LayoutBounds::try_new(64, 32).map_err(|_| AllocError::unsupported_layout())?;
        // SAFETY: Each model allocator owns a separate host-allocated region.
        Ok(unsafe { ByLayout::new(model(8192, 256), bounds, model(8192, 256)) })
    }

    fn supports(&self, layout: Layout) -> bool {
        layout.size() <= 8192 && layout.align() <= 256
    }
}

impl AllocatorFactory for FallbackFactory {
    type Allocator = ConformanceFallback;

    fn create(&mut self) -> Result<Self::Allocator, AllocError> {
        // SAFETY: Each model allocator owns a separate host-allocated region.
        Ok(unsafe {
            Fallback::new(
                model(8192, 256),
                model(8192, 256),
                FallbackPolicy::default(),
            )
        })
    }

    fn supports(&self, layout: Layout) -> bool {
        layout.size() <= 2048 && layout.align() <= 256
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

fn nested_live_blocks(allocator: &impl Inspect, index: usize) -> Option<usize> {
    let mut nodes = [None; 8];
    let mut counters = [None; 0];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    output.capture(allocator);
    output
        .nodes()
        .get(index)
        .and_then(Option::as_ref)
        .and_then(|node| node.stats().live_blocks())
}

fn assert_conformance<F: AllocatorFactory>(factory: F, seed: u64) {
    let options = ConformanceOptions {
        seed,
        steps: 128,
        max_live_blocks: 8,
        max_request_size: 96,
        max_alignment: 64,
    };
    let mut runner = ConformanceRunner::new(factory, options);
    let report = runner.run();
    assert_eq!(report.cases_run, report.cases_passed);
    assert!(report.failures.is_empty());
    assert!(report.skipped_cases.is_empty());
}

#[test]
fn by_layout_resizes_across_routes_and_rejects_cross_route_in_place_changes() {
    let bounds = LayoutBounds::try_new(16, 8).unwrap_or_else(|_| panic!("bounds must be valid"));
    // SAFETY: Each model owns an independent host allocation for its backing region.
    let allocator = unsafe { ByLayout::new(model(64, 8), bounds, model(128, 16)) };
    let old = request(8, 8);
    let crossing = request(24, 8);
    let mut pointer = allocator
        .try_allocate_zeroed(old.exact())
        .unwrap_or_else(|error| panic!("primary allocation failed: {error}"));
    assert_eq!(nested_live_blocks(&allocator, 2), Some(1));
    assert_eq!(nested_live_blocks(&allocator, 4), Some(0));
    // SAFETY: Zeroed issuance initialized the entire private grant.
    unsafe {
        assert_eq!(
            from_raw_parts(pointer.pointer().as_ptr(), pointer.granted_len()),
            &[0; 8]
        );
        pointer
            .pointer()
            .as_ptr()
            .write_bytes(0x91, old.layout().size())
    };
    // SAFETY: The owner and exact old request are unique; route crossing rejects before forwarding.
    assert_eq!(
        unsafe { allocator.try_resize_in_place(&mut pointer, crossing.exact()) },
        Err(AllocError::unsupported_layout())
    );
    // SAFETY: A failed in-place route change preserves the original live block and bytes.
    assert!(
        unsafe { from_raw_parts(pointer.pointer().as_ptr(), 8) }
            .iter()
            .all(|byte| *byte == 0x91)
    );
    // SAFETY: Moving resize allocates the secondary block and releases the old primary owner last.
    let ranges = [ResizeRange {
        source_offset: 0,
        destination_offset: 0,
        len: 8,
    }];
    unsafe { allocator.try_resize(&mut pointer, crossing.exact(), &ranges) }
        .unwrap_or_else(|error| panic!("cross-route move must succeed: {error}"));
    // SAFETY: Resize guarantees preservation of the initialized prefix.
    assert!(
        unsafe { from_raw_parts(pointer.pointer().as_ptr(), 8) }
            .iter()
            .all(|byte| *byte == 0x91)
    );
    assert_eq!(nested_live_blocks(&allocator, 2), Some(0));
    assert_eq!(nested_live_blocks(&allocator, 4), Some(1));
    // SAFETY: The moved pointer is now owned by the secondary route for `crossing`.
    unsafe { allocator.release(pointer) };
}

#[test]
fn fallback_header_routes_release_and_resize_owners_exactly() {
    // SAFETY: Each model owns an independent host allocation for its backing region.
    let allocator =
        unsafe { Fallback::new(model(32, 8), model(128, 8), FallbackPolicy::default()) };
    let old = request(8, 8);
    let new = request(24, 8);
    let mut pointer = allocator
        .try_allocate(old.exact())
        .unwrap_or_else(|error| panic!("primary allocation must fit with owner header: {error}"));
    // SAFETY: The returned payload covers eight bytes and is uniquely owned.
    unsafe { pointer.pointer().as_ptr().write_bytes(0x47, 8) };
    // SAFETY: Resize allocates a secondary owner before releasing the old primary block.
    let ranges = [ResizeRange {
        source_offset: 0,
        destination_offset: 0,
        len: 8,
    }];
    unsafe { allocator.try_resize(&mut pointer, new.exact(), &ranges) }
        .unwrap_or_else(|error| panic!("fallback resize must switch owners: {error}"));
    // SAFETY: The initialized prefix remains valid after the moving resize.
    assert!(
        unsafe { from_raw_parts(pointer.pointer().as_ptr(), 8) }
            .iter()
            .all(|byte| *byte == 0x47)
    );
    assert_eq!(nested_live_blocks(&allocator, 2), Some(0));
    assert_eq!(nested_live_blocks(&allocator, 4), Some(1));
    // SAFETY: The embedded owner tag identifies the exact secondary backend and normalized request.
    unsafe { allocator.release(pointer) };
    assert_eq!(nested_live_blocks(&allocator, 4), Some(0));
}

#[test]
fn failed_route_resize_preserves_old_pointer_contents_and_owner() {
    let bounds = LayoutBounds::try_new(16, 8).unwrap_or_else(|_| panic!("bounds must be valid"));
    // SAFETY: Each model owns an independent host allocation for its backing region.
    let allocator = unsafe { ByLayout::new(model(32, 8), bounds, model(32, 8)) };
    let old = request(8, 8);
    let too_large = request(40, 8);
    let mut pointer = allocator
        .try_allocate(old.exact())
        .unwrap_or_else(|error| panic!("old allocation must fit: {error}"));
    // SAFETY: The uniquely owned block covers the eight initialized bytes.
    unsafe { pointer.pointer().as_ptr().write_bytes(0xE3, 8) };
    // SAFETY: Both routes reject the replacement before the old owner is released.
    let ranges = [ResizeRange {
        source_offset: 0,
        destination_offset: 0,
        len: 8,
    }];
    assert!(unsafe { allocator.try_resize(&mut pointer, too_large.exact(), &ranges) }.is_err());
    // SAFETY: Failed movement leaves the exact original pointer and payload live.
    assert!(
        unsafe { from_raw_parts(pointer.pointer().as_ptr(), 8) }
            .iter()
            .all(|byte| *byte == 0xE3)
    );
    assert_eq!(nested_live_blocks(&allocator, 2), Some(1));
    // SAFETY: The failed resize preserved this original owner and request.
    unsafe { allocator.release(pointer) };
}

#[test]
fn fallback_inspection_distinguishes_both_backend_subtrees() {
    // SAFETY: Each model owns an independent host allocation for its backing region.
    let allocator = unsafe { Fallback::new(model(64, 8), model(64, 8), FallbackPolicy::default()) };
    let mut nodes = [None; 5];
    let mut counters = [None; 0];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    assert_eq!(output.capture(&allocator).nodes_written(), 5);
    assert_eq!(
        output
            .nodes()
            .get(1)
            .and_then(Option::as_ref)
            .and_then(|node| node.instance_index()),
        Some(0)
    );
    assert_eq!(
        output
            .nodes()
            .get(3)
            .and_then(Option::as_ref)
            .and_then(|node| node.instance_index()),
        Some(1)
    );
    assert_eq!(
        output
            .nodes()
            .get(2)
            .and_then(Option::as_ref)
            .and_then(|node| node.parent())
            .map(|parent| parent.as_usize()),
        Some(1)
    );
}

#[test]
fn fallback_inspection_keeps_backend_nodes_when_counter_buffer_truncates() {
    // SAFETY: The independent model regions make the primary capacity failure retryable.
    let allocator =
        unsafe { Fallback::new(model(16, 64), model(256, 64), FallbackPolicy::default()) };
    let request = request(8, 8);
    let pointer = allocator
        .try_allocate(request.exact())
        .unwrap_or_else(|error| panic!("secondary allocation must succeed: {error}"));

    let mut nodes = [None; 5];
    let mut counters = [None; 1];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    let report = output.capture(&allocator);
    assert_eq!(report.nodes_written(), 5);
    assert!(!report.nodes_truncated());
    assert_eq!(report.counters_written(), 1);
    assert!(report.counters_truncated());
    assert_eq!(allocator.diagnostics().secondary_recoveries(), 1);
    // SAFETY: The owner header identifies the secondary model and exact request.
    unsafe { allocator.release(pointer) };
}

#[test]
fn fallback_remains_send_when_backend_handles_are_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Fallback<&'static FailingAllocator, &'static FailingAllocator>>();
}

#[test]
fn default_fallback_retries_exhaustion_and_unsupported_alignment() {
    // SAFETY: The two model allocators own independent host regions.
    let exhausted_primary =
        unsafe { Fallback::new(model(16, 64), model(256, 64), FallbackPolicy::default()) };
    let small_request = request(8, 8);
    let pointer = exhausted_primary
        .try_allocate(small_request.exact())
        .unwrap_or_else(|error| panic!("exhausted primary must fall back: {error}"));
    assert_eq!(nested_live_blocks(&exhausted_primary, 2), Some(0));
    assert_eq!(nested_live_blocks(&exhausted_primary, 4), Some(1));
    // SAFETY: The fallback header records the secondary backend and exact normalized request.
    unsafe { exhausted_primary.release(pointer) };

    // SAFETY: The two model allocators own independent host regions.
    let unsupported_primary =
        unsafe { Fallback::new(model(256, 8), model(512, 64), FallbackPolicy::default()) };
    let over_aligned = request(8, 64);
    let pointer = unsupported_primary
        .try_allocate(over_aligned.exact())
        .unwrap_or_else(|error| panic!("unsupported primary alignment must fall back: {error}"));
    assert_eq!(pointer.pointer().as_ptr().align_offset(64), 0);
    assert_eq!(nested_live_blocks(&unsupported_primary, 2), Some(0));
    assert_eq!(nested_live_blocks(&unsupported_primary, 4), Some(1));
    // SAFETY: The header retains the secondary owner and payload offset for the original request.
    unsafe { unsupported_primary.release(pointer) };
}

#[test]
fn fallback_preserves_retry_policy_errors_and_returns_the_last_attempt_error() {
    let primary = Quota::new(model(256, 64), QuotaLimits::new(0, 0));
    // SAFETY: The quota and secondary model own independent host regions.
    let no_retry = unsafe { Fallback::new(primary, model(256, 64), FallbackPolicy::default()) };
    let allocation = request(8, 8);
    assert_eq!(
        no_retry
            .try_allocate(allocation.exact())
            .expect_err("operation must reject this request"),
        AllocError::quota_exceeded()
    );
    assert_eq!(nested_live_blocks(&no_retry, 5), Some(0));

    let primary = Quota::new(model(256, 64), QuotaLimits::new(0, 0));
    // SAFETY: The quota and secondary model own independent host regions.
    let retry_quota = unsafe {
        Fallback::new(
            primary,
            model(256, 64),
            FallbackPolicy::new(true, true, true, false),
        )
    };
    let pointer = retry_quota
        .try_allocate(allocation.exact())
        .unwrap_or_else(|error| panic!("explicit quota retry must use secondary: {error}"));
    assert_eq!(retry_quota.diagnostics().retry_quota_exceeded(), 1);
    assert_eq!(retry_quota.diagnostics().secondary_recoveries(), 1);
    assert_eq!(nested_live_blocks(&retry_quota, 5), Some(1));
    // SAFETY: The fallback tag identifies the secondary owner for `allocation`.
    unsafe { retry_quota.release(pointer) };
    assert_eq!(nested_live_blocks(&retry_quota, 5), Some(0));

    // SAFETY: Both fixtures fail without creating allocations or overlapping live ranges.
    let quota_then_exhausted = unsafe {
        Fallback::new(
            FailingAllocator {
                error: AllocError::quota_exceeded(),
            },
            FailingAllocator {
                error: AllocError::exhausted(),
            },
            FallbackPolicy::new(true, true, true, false),
        )
    };
    let summary = match quota_then_exhausted.try_allocate(allocation.exact()) {
        Ok(_) => panic!("both backend attempts must fail"),
        Err(error) => error,
    };
    assert_eq!(summary.kind(), AllocErrorKind::Exhausted);
    assert_eq!(summary.first_cause().kind(), AllocErrorKind::QuotaExceeded);
    assert!(summary.flags().contains(ErrorFlags::quota_exceeded()));
    assert!(summary.flags().contains(ErrorFlags::exhausted()));
    assert_eq!(summary.failure_count(), 2);

    // SAFETY: Neither fixture can return a pointer or create overlapping live ranges.
    let both_fail = unsafe {
        Fallback::new(
            FailingAllocator {
                error: AllocError::exhausted(),
            },
            FailingAllocator {
                error: AllocError::unsupported_layout(),
            },
            FallbackPolicy::default(),
        )
    };
    let both_error = match both_fail.try_allocate(allocation.exact()) {
        Ok(_) => panic!("both backends must fail"),
        Err(error) => error,
    };
    assert_eq!(both_error.kind(), AllocErrorKind::UnsupportedLayout);
    assert_eq!(both_error.first_cause().kind(), AllocErrorKind::Exhausted);
    assert_eq!(
        both_error.final_cause().kind(),
        AllocErrorKind::UnsupportedLayout
    );
    assert!(both_error.flags().contains(ErrorFlags::exhausted()));
    assert!(
        both_error
            .flags()
            .contains(ErrorFlags::unsupported_layout())
    );
    assert_eq!(both_error.failure_count(), 2);
    assert!(!both_error.context_truncated());
    assert_eq!(both_fail.diagnostics().retry_exhausted(), 1);
    assert_eq!(both_fail.diagnostics().secondary_failures(), 1);
}

#[test]
fn fallback_preserves_backend_domain_in_a_two_failure_summary() {
    let domain = BackendDomain::windows_last_error();
    // SAFETY: Both fixtures fail without creating allocations or overlapping live ranges.
    let allocator = unsafe {
        Fallback::new(
            FailingAllocator {
                error: AllocError::exhausted(),
            },
            FailingAllocator {
                error: AllocError::backend(domain, -42),
            },
            FallbackPolicy::default(),
        )
    };
    let error = match allocator.try_allocate(request(8, 8).exact()) {
        Ok(_) => panic!("both backends must fail"),
        Err(error) => error,
    };
    assert_eq!(error.first_cause().kind(), AllocErrorKind::Exhausted);
    assert_eq!(error.final_cause().kind(), AllocErrorKind::Backend);
    assert_eq!(
        error
            .final_cause()
            .backend()
            .map(|backend| backend.domain()),
        Some(domain)
    );
    assert_eq!(
        error.final_cause().backend().map(|backend| backend.code()),
        Some(-42)
    );
    assert!(error.flags().contains(ErrorFlags::backend()));
}

#[test]
fn fallback_requires_every_primary_category_to_be_retryable() {
    let aggregate = AllocError::exhausted().with_prior(AllocError::quota_exceeded());
    // SAFETY: Both fixtures fail without creating allocations or overlapping live ranges.
    let allocator = unsafe {
        Fallback::new(
            FailingAllocator { error: aggregate },
            FailingAllocator {
                error: AllocError::unsupported_layout(),
            },
            FallbackPolicy::default(),
        )
    };
    assert_eq!(
        allocator
            .try_allocate(request(8, 8).exact())
            .expect_err("operation must reject this request"),
        aggregate
    );
    assert_eq!(allocator.diagnostics().retry_exhausted(), 0);
    assert_eq!(allocator.diagnostics().secondary_failures(), 0);

    let denied_errors = [
        AllocError::metadata_exhausted(),
        AllocError::corrupt_state(),
        AllocError::backend(BackendDomain::unknown(), 7),
    ];
    for error in denied_errors {
        // SAFETY: Both fixtures fail without creating allocations or overlapping live ranges.
        let denied = unsafe {
            Fallback::new(
                FailingAllocator { error },
                FailingAllocator {
                    error: AllocError::exhausted(),
                },
                FallbackPolicy::new(true, true, true, true),
            )
        };
        assert_eq!(
            denied
                .try_allocate(request(8, 8).exact())
                .expect_err("operation must reject this request"),
            error
        );
        assert_eq!(denied.diagnostics().secondary_failures(), 0);
    }
}

#[test]
fn fallback_can_explicitly_retry_would_block_without_changing_primary_state() {
    let request = request(8, 8);
    // SAFETY: The primary never allocates and the secondary owns a separate model region.
    let no_retry = unsafe {
        Fallback::new(
            FailingAllocator {
                error: AllocError::would_block(),
            },
            model(256, 64),
            FallbackPolicy::default(),
        )
    };
    assert_eq!(
        no_retry
            .try_allocate(request.exact())
            .expect_err("operation must reject this request"),
        AllocError::would_block()
    );
    assert_eq!(no_retry.diagnostics().retry_would_block(), 0);

    // SAFETY: Returning WouldBlock leaves the primary unchanged; the separate secondary owns its region.
    let retry = unsafe {
        Fallback::new(
            FailingAllocator {
                error: AllocError::would_block(),
            },
            model(256, 64),
            FallbackPolicy::new(true, true, false, true),
        )
    };
    let pointer = retry
        .try_allocate(request.exact())
        .unwrap_or_else(|error| panic!("explicit WouldBlock retry must succeed: {error}"));
    assert_eq!(retry.diagnostics().retry_would_block(), 1);
    assert_eq!(retry.diagnostics().secondary_recoveries(), 1);
    // SAFETY: The owner tag identifies the secondary model for this exact request.
    unsafe { retry.release(pointer) };
}

#[test]
fn by_layout_and_fallback_pass_allocx_testkit_conformance() {
    assert_conformance(ByLayoutFactory, 0xB7_1A);
    assert_conformance(FallbackFactory, 0xFA_11_BA_C0);
}

#[test]
fn fallback_header_never_turns_backend_bytes_into_payload_authority() {
    let primary = GrantRecorder::<_, 4>::new(model(128, 64));
    let secondary = GrantRecorder::<_, 4>::new(model(1024, 64));
    // SAFETY: The two models own disjoint regions, and these handles keep them live.
    let route = unsafe { Fallback::new(&primary, &secondary, FallbackPolicy::default()) };
    let first = request(19, 32);
    let next = request(100, 32);
    let old = route
        .try_allocate(first.with_ceiling(96).expect("valid payload and header"))
        .expect("valid payload and header");
    assert_eq!(old.granted_len(), 19);
    assert_eq!(old.request(), first);
    let inner = primary.last_goal().expect("valid payload and header");
    assert!(inner.request().layout().size() > 19);
    assert_eq!(inner, inner.request().exact());
    // A moving replacement cannot overlap the original header or payload (C3/C8).
    let mut block = old;
    // SAFETY: Byte 18 is in the exclusively owned live payload, not its header.
    unsafe { block.pointer().as_ptr().add(18).write(0xe3) };
    // SAFETY: Move the only initialized byte; both bounds are inside the actual records.
    unsafe {
        route.try_resize(
            &mut block,
            next.with_ceiling(160).expect("valid payload and header"),
            &[ResizeRange {
                source_offset: 18,
                destination_offset: 99,
                len: 1,
            }],
        )
    }
    .expect("valid payload and header");
    assert_eq!(block.granted_len(), 100);
    assert_eq!(block.request(), next);
    assert_eq!(primary.live(), 0);
    let new_inner = secondary.last_goal().expect("valid payload and header");
    assert!(new_inner.request().layout().size() > 100);
    assert_eq!(new_inner, new_inner.request().exact());
    // SAFETY: The mapping initialized the final payload byte in the new record.
    assert_eq!(unsafe { block.pointer().as_ptr().add(99).read() }, 0xe3);
    // SAFETY: Return the unique receipt to its own route, including the original request.
    unsafe { route.release(block) };
    assert_eq!((primary.live(), secondary.live()), (0, 0));
    assert_eq!((primary.mismatches(), secondary.mismatches()), (0, 0));
}
