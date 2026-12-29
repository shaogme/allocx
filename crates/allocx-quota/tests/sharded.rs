#![cfg(all(
    feature = "sharded",
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]

use std::{
    alloc::Layout,
    cell::Cell,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::eq,
};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, InPlaceResize, LiveBlock, Release, ResizeRange,
};
use allocx_quota::{QuotaInitReason, QuotaLimits, ShardedQuota, Watermarks};
use allocx_testkit::{
    AllocatorFactory, ConformanceOptions, ConformanceRunner, ModelAllocator, ModelConfig,
};

struct QuotaFactory;

struct Failing<'a>(&'a Cell<usize>);

impl AllocatorFactory for QuotaFactory {
    type Allocator = ShardedQuota<ModelAllocator, 3>;

    fn create(&mut self) -> Result<Self::Allocator, AllocError> {
        let inner = ModelAllocator::new(ModelConfig {
            region_bytes: 16384,
            max_alignment: 256,
            max_metadata_records: 64,
        })?;
        ShardedQuota::try_new(inner, QuotaLimits::new(16384, 64), marks(256, 4))
            .map_err(|_| AllocError::corrupt_state())
    }

    fn supports(&self, layout: Layout) -> bool {
        layout.size() <= 16384 && layout.align() <= 256
    }
}

impl Failing<'_> {
    fn before_attempt(&self) {
        self.0.set(self.0.get() + 1);
        assert_ne!(self.0.get(), 1, "injected failure before allocation");
    }
}

// SAFETY: The only injected unwind occurs before any block creation.
unsafe impl Allocate for Failing<'_> {
    fn try_allocate(&self, _: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.before_attempt();
        Err(AllocError::would_block())
    }
}

// SAFETY: This allocator never creates a block.
unsafe impl Release for Failing<'_> {
    unsafe fn release(&self, _: LiveBlock) {}
}

fn marks(bytes: usize, blocks: usize) -> Watermarks {
    Watermarks::new(
        QuotaLimits::new(bytes / 2, blocks / 2),
        QuotaLimits::new(bytes, blocks),
    )
}

fn request(bytes: usize, align: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(bytes, align).expect("layout")).expect("request")
}

fn model() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 512,
        max_alignment: 16,
        max_metadata_records: 12,
    })
    .expect("model")
}

#[test]
fn construction_checks_effective_bits_watermarks_and_returns_the_domain() {
    let inner = model();
    let err = ShardedQuota::<_, 0>::try_new(&inner, QuotaLimits::new(1, 1), Watermarks::global())
        .err()
        .expect("no lanes");
    assert_eq!(err.reason(), QuotaInitReason::ZeroLanes);
    assert!(eq(err.into_inner(), &inner));
    let half = 1_usize << (usize::BITS / 2);
    let limit = QuotaLimits::new(half, half);
    let err = ShardedQuota::<_, 1>::try_new(&inner, limit, Watermarks::global())
        .err()
        .expect("too wide");
    assert_eq!(err.reason(), QuotaInitReason::LimitsNotPackable);
    let limit = QuotaLimits::new(half - 1, half - 1);
    let q = ShardedQuota::<_, 2>::try_new(&inner, limit, Watermarks::global())
        .expect("exact bit boundary");
    assert_eq!(q.try_snapshot().expect("snapshot").global(), limit);
    let limit = QuotaLimits::new(8, usize::MAX);
    let q = ShardedQuota::<_, 1>::try_new(&inner, limit, marks(8, 8)).expect("effective");
    assert_eq!(q.limits(), limit);
    assert_eq!(
        q.try_snapshot().expect("snapshot").global(),
        QuotaLimits::new(8, 8)
    );
    assert!(q.lane(1).is_none());
    for bad in [
        marks(9, 1),
        marks(8, 9),
        Watermarks::new(limit, QuotaLimits::new(8, 1)),
    ] {
        assert_eq!(
            ShardedQuota::<_, 1>::try_new(&inner, limit, bad)
                .err()
                .expect("watermarks")
                .reason(),
            QuotaInitReason::InvalidWatermarks
        );
    }
    for limit in [
        QuotaLimits::new(0, usize::MAX),
        QuotaLimits::new(usize::MAX, 0),
    ] {
        let empty =
            ShardedQuota::<_, 1>::try_new(&inner, limit, Watermarks::global()).expect("zero state");
        assert_eq!(
            empty
                .try_allocate(request(1, 1).exact())
                .expect_err("operation must reject this request"),
            AllocError::quota_exceeded()
        );
        assert_eq!(
            empty.try_snapshot().expect("zero").global(),
            QuotaLimits::new(0, 0)
        );
    }
    assert_eq!(
        q.try_allocate(request(isize::MAX as usize, 1).exact())
            .expect_err("operation must reject this request"),
        AllocError::quota_exceeded()
    );
}

#[test]
fn miss_refills_release_rebalances_and_exclusive_reclaim_is_not_trim() {
    let limits = QuotaLimits::new(64 << 20, 65536);
    if usize::BITS < 64 {
        return;
    }
    let mut q = ShardedQuota::<_, 8>::try_new(
        model(),
        limits,
        Watermarks::new(QuotaLimits::new(16384, 32), QuotaLimits::new(65536, 128)),
    )
    .expect("quota");
    let spec = request(64, 8);
    let ptr = q.try_allocate(spec.exact()).expect("first");
    let sample = q.try_snapshot().expect("sample");
    assert_eq!(sample.cached(), QuotaLimits::new(16384, 32));
    assert_eq!(sample.live_requested_bytes(), 64);
    let second = q.lane(1).expect("second");
    // SAFETY: Same root; unique allocation with original request.
    unsafe { second.release(ptr) };
    let idle = q.try_snapshot().expect("idle");
    assert_eq!(idle.live_blocks(), 0);
    assert_eq!(idle.cached(), QuotaLimits::new(16448, 33));
    let ptr = second.try_allocate(spec.exact()).expect("local");
    assert_eq!(q.try_snapshot().expect("local").global(), idle.global());
    q.reclaim_idle().expect("maintenance");
    assert_eq!(
        q.snapshot_mut().expect("reclaimed").cached(),
        QuotaLimits::new(0, 0)
    );
    // SAFETY: Reclaim moves only unused credit; this owner remains valid.
    unsafe { q.release(ptr) };
}

#[test]
fn resize_charges_only_delta_and_failure_preserves_all_ranges() {
    let q = ShardedQuota::<_, 2>::try_new(model(), QuotaLimits::new(32, 1), marks(16, 1))
        .expect("quota");
    let other = q.lane(1).expect("other");
    let old = request(8, 8);
    let big = request(32, 16);
    let mut ptr = q.try_allocate(old.exact()).expect("allocate");
    let ranges = [
        ResizeRange {
            source_offset: 0,
            destination_offset: 4,
            len: 1,
        },
        ResizeRange {
            source_offset: 4,
            destination_offset: 0,
            len: 1,
        },
    ];
    // SAFETY: Each transition uses the current unique block, valid offsets
    // for the two initialized bytes, and its exact live request.
    unsafe {
        ptr.pointer().write(0xA5);
        ptr.pointer().add(4).write(0xB1);
        // A second independent allocation is not a net resize.
        assert_eq!(
            other
                .try_allocate(big.exact())
                .expect_err("operation must reject this request"),
            AllocError::quota_exceeded()
        );
        assert_eq!(
            other.try_resize(&mut ptr, request(24, 32).exact(), &ranges),
            Err(AllocError::unsupported_layout())
        );
        assert_eq!(ptr.pointer().read(), 0xA5);
        assert_eq!(ptr.pointer().add(4).read(), 0xB1);
        other
            .try_resize(&mut ptr, big.exact(), &ranges)
            .expect("grow");
        assert_eq!(ptr.pointer().read(), 0xB1);
        assert_eq!(ptr.pointer().add(4).read(), 0xA5);
        assert_eq!(q.try_snapshot().expect("grown").live_requested_bytes(), 32);
        assert_eq!(
            q.try_resize_in_place(&mut ptr, request(40, 16).exact()),
            Err(AllocError::quota_exceeded())
        );
        let narrow = request(8, 16);
        q.try_resize_in_place(&mut ptr, narrow.exact())
            .expect("shrink");
        other
            .try_resize_in_place(&mut ptr, big.exact())
            .expect("grow in place");
        q.try_resize(&mut ptr, old.exact(), &ranges)
            .expect("shrink");
        assert_eq!(ptr.pointer().read(), 0xA5);
        let changed = request(8, 16);
        q.try_resize(&mut ptr, changed.exact(), &ranges)
            .expect("alignment only");
        assert_eq!(ptr.pointer().read(), 0xB1);
        other.release(ptr);
    }
    assert_eq!(q.try_snapshot().expect("released").live_blocks(), 0);
}

#[test]
fn rejection_skips_inner_while_errors_and_unwinds_recover_every_credit() {
    let calls = Cell::new(0);
    let quota =
        ShardedQuota::<_, 2>::try_new(Failing(&calls), QuotaLimits::new(16, 1), marks(8, 1))
            .expect("quota");
    assert_eq!(
        quota
            .try_allocate(request(17, 1).exact())
            .expect_err("operation must reject this request"),
        AllocError::quota_exceeded()
    );
    assert_eq!(calls.get(), 0);
    let unwind = catch_unwind(AssertUnwindSafe(|| {
        quota.try_allocate(request(8, 1).exact())
    }));
    assert!(unwind.is_err());
    let result = quota
        .lane(1)
        .expect("second")
        .try_allocate(request(16, 1).exact());
    assert_eq!(
        result.expect_err("operation must reject this request"),
        AllocError::would_block()
    );
    assert_eq!(calls.get(), 2);
    assert_eq!(
        quota.try_snapshot().expect("idle").live_requested_bytes(),
        0
    );
}

#[test]
fn conformance_includes_the_wrapper_domain() {
    let options = ConformanceOptions {
        seed: 0xA11C,
        steps: 128,
        max_live_blocks: 8,
        max_request_size: 96,
        max_alignment: 64,
    };
    let report = ConformanceRunner::new(QuotaFactory, options).run();
    assert_eq!(report.cases_run, report.cases_passed);
    assert!(report.failures.is_empty());
    assert!(report.skipped_cases.is_empty());
}

#[cfg(not(miri))]
fn small_states<const N: usize>() {
    for bytes in 0..=8 {
        for blocks in 0..=3 {
            let limit = QuotaLimits::new(bytes, blocks);
            let high = if blocks == 0 { 0 } else { bytes };
            for settings in [
                Watermarks::global(),
                marks(high, blocks.min(high)),
                marks(high / 2, blocks.min(high) / 2),
            ] {
                let q = ShardedQuota::<_, N>::try_new(model(), limit, settings).expect("settings");
                for i in 0..N {
                    for j in 0..N {
                        let first = q.lane(i).expect("first");
                        let second = q.lane(j).expect("second");
                        for size in 1..=9 {
                            let req = request(size, 1);
                            let ptr = first.try_allocate(req.exact());
                            assert_eq!(ptr.is_ok(), size <= bytes && blocks > 0);
                            let Ok(mut ptr) = ptr else {
                                continue;
                            };
                            let mut current = req;
                            for next in (1..=9).rev() {
                                let replacement = request(next, 1);
                                // SAFETY: No initialized bytes; the current owner and exact request follow every success.
                                let changed = unsafe {
                                    second.try_resize(&mut ptr, replacement.exact(), &[])
                                };
                                assert_eq!(changed.is_ok(), next <= bytes);
                                if changed.is_ok() {
                                    current = replacement;
                                    assert_eq!(ptr.request(), replacement);
                                }
                                let used = q.try_snapshot().expect("current owner");
                                assert_eq!(used.live_requested_bytes(), current.layout().size());
                                assert_eq!(used.live_blocks(), 1);
                            }
                            // SAFETY: The last successful replacement is the only live owner.
                            unsafe { first.release(ptr) };
                            let used = q.try_snapshot().expect("post release");
                            assert_eq!(used.live_blocks(), 0);
                            let ptr = first.try_allocate(req.exact()).expect("first fits again");
                            for other in 1..=9 {
                                let extra = request(other, 1);
                                let result = second.try_allocate(extra.exact());
                                assert_eq!(result.is_ok(), size + other <= bytes && blocks >= 2);
                                let used = q.try_snapshot().expect("accounted");
                                let combined = size + if result.is_ok() { other } else { 0 };
                                assert_eq!(used.live_requested_bytes(), combined);
                                assert_eq!(used.live_blocks(), 1 + usize::from(result.is_ok()));
                                assert_eq!(
                                    used.cached().max_live_bytes()
                                        + used.global().max_live_bytes()
                                        + combined,
                                    high
                                );
                                assert_eq!(
                                    used.cached().max_live_blocks()
                                        + used.global().max_live_blocks()
                                        + used.live_blocks(),
                                    blocks.min(high)
                                );
                                if let Ok(p) = result {
                                    // SAFETY: Unique second owner returned in this root.
                                    unsafe { first.release(p) };
                                }
                            }
                            // SAFETY: The successful first allocation still has its original request.
                            unsafe { second.release(ptr) };
                        }
                    }
                }
            }
        }
    }
}

#[test]
#[cfg(not(miri))]
fn exhaustive_small_quiescent_two_owner_transitions_match_a_serial_ledger() {
    small_states::<2>();
    small_states::<3>();
}

#[cfg(feature = "inspect-ext")]
#[test]
fn detail_sharded_snapshot_reuses_the_same_read() {
    use allocx_core::{
        InspectOutput,
        diagnostics::{DiagnosticRequest, Reading},
    };
    use allocx_quota::diag::SNAPSHOT;

    let q = ShardedQuota::<_, 2>::try_new(model(), QuotaLimits::new(16, 2), Watermarks::global())
        .expect("quota");
    let req = request(8, 1);
    let p = q.try_allocate(req.exact()).expect("charged");
    let mut nodes = [None; 2];
    let mut details = [None];
    let mut out = InspectOutput::with_diagnostics(
        &mut nodes,
        &mut [],
        &mut details,
        DiagnosticRequest::cheap(),
    )
    .expect("out");
    let report = out.capture(&q);
    assert_eq!(report.nodes_written(), 2);
    assert!(report.counters_truncated());
    assert_eq!(
        out.nodes()[0].expect("node").stats().live_requested_bytes(),
        Some(8)
    );
    let row = out.diagnostics()[0].expect("status");
    assert_eq!(row.def, &SNAPSHOT);
    assert_eq!(row.value, Reading::Exact(1));
    // SAFETY: Same live address and exact request.
    unsafe { q.release(p) };
}
