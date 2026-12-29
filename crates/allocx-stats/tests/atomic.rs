#![cfg(all(
    feature = "atomic",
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

use std::{alloc::Layout, ptr::eq};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, ErrorFlags, InPlaceResize, Inspect,
    InspectNodeIndex, InspectOutput, LiveBlock, MemoryStats, Release, Trim, TrimError, TrimReport,
};
use allocx_stats::{AtomicStats, PeakMode};
use allocx_testkit::{ModelAllocator, ModelConfig};

struct Failure;

// SAFETY: Fails before allocating or mutating storage.
unsafe impl Allocate for Failure {
    fn try_allocate(&self, _: AllocGoal) -> Result<LiveBlock, AllocError> {
        Err(AllocError::exhausted()
            .with_prior(AllocError::quota_exceeded())
            .with_prior(AllocError::exhausted()))
    }
}

// SAFETY: No blocks are created.
unsafe impl Release for Failure {
    unsafe fn release(&self, _: LiveBlock) {}
}

// SAFETY: The progress report uses no live storage.
unsafe impl Trim for Failure {
    fn try_trim(&mut self, target: usize) -> Result<TrimReport, TrimError> {
        if target == 0 {
            Ok(TrimReport::new(0, 0))
        } else {
            Err(TrimError::new(
                TrimReport::new(2, 1),
                AllocError::would_block(),
            ))
        }
    }
}

impl Inspect for Failure {
    fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        out.push_node("test::Failure", None, parent, MemoryStats::default());
    }
}

fn request(bytes: usize, alignment: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(bytes, alignment).expect("layout"))
        .expect("request")
}

#[test]
fn empty_constructor_returns_handle_and_disabled_peak_remains_unknown() {
    let inner = Failure;
    let error = AtomicStats::<_, 0>::try_new(&inner, PeakMode::Off)
        .err()
        .expect("zero");
    assert!(eq(error.into_inner(), &inner));
    let a = AtomicStats::<_, 2>::try_new(&inner, PeakMode::Off).expect("lanes");
    assert!(a.lane(2).is_none());
    assert_eq!(
        a.try_snapshot().expect("exact").stats().peak_live_bytes(),
        None
    );
}

#[test]
fn raw_flags_are_counted_once_per_category_and_partial_trim_is_preserved() {
    let mut a = AtomicStats::<_, 2>::try_new(Failure, PeakMode::Exact).expect("stats");
    let req = request(8, 1);
    for index in [0, 1, 1] {
        assert_eq!(
            a.lane(index)
                .expect("lane")
                .try_allocate(req.exact())
                .expect_err("operation must reject this request"),
            Failure
                .try_allocate(req.exact())
                .expect_err("operation must reject this request")
        );
    }
    assert_eq!(a.try_trim(0), Ok(TrimReport::new(0, 0)));
    assert_eq!(
        a.try_trim(8),
        Err(TrimError::new(
            TrimReport::new(2, 1),
            AllocError::would_block()
        ))
    );
    let sample = a.snapshot_mut();
    assert_eq!(sample.stats().failed_requests(), Some(3));
    assert_eq!(sample.stats().peak_live_bytes(), Some(0));
    assert_eq!(sample.failed_category(ErrorFlags::exhausted()), Some(3));
    assert_eq!(
        sample.failed_category(ErrorFlags::quota_exceeded()),
        Some(3)
    );
    assert_eq!(sample.failed_category(ErrorFlags::backend()), Some(0));
    assert_eq!(
        sample.failed_category(ErrorFlags::exhausted().union(ErrorFlags::backend())),
        None
    );
    assert_eq!(sample.trim_failures(), 1);
    let mut nodes = [None; 2];
    let mut counters = [None; 1];
    let mut out = InspectOutput::new(&mut nodes, &mut counters).expect("buffers");
    let report = out.capture(&a);
    assert!(report.counters_truncated());
    assert_eq!(report.nodes_written(), 2);
    assert_eq!(
        out.nodes()[1]
            .as_ref()
            .expect("child")
            .parent()
            .expect("parent")
            .as_usize(),
        0
    );
    let mut nodes = [None; 1];
    let mut counters = [None; 10];
    let mut out = InspectOutput::new(&mut nodes, &mut counters).expect("buffers");
    let report = out.capture(&a.lane(1).expect("lane"));
    assert!(report.nodes_truncated());
    assert!(!report.counters_truncated());
    assert_eq!(out.counter(2).expect("trim").value(), 1);
}

#[test]
fn cross_lane_resize_tracks_deltas_without_promoting_failures_to_allocation_errors() {
    let model = ModelAllocator::new(ModelConfig {
        region_bytes: 64,
        max_alignment: 16,
        max_metadata_records: 4,
    })
    .expect("model");
    let mut a = AtomicStats::<_, 3>::try_new(model, PeakMode::Exact).expect("stats");
    let x = a.lane(1).expect("one");
    let y = a.lane(2).expect("two");
    let old = request(8, 8);
    let big = request(32, 8);
    let bad = request(24, 32);
    let mut ptr = x.try_allocate(old.exact()).expect("block");
    // SAFETY: Same domain, exact current owner, no initialized bytes.
    unsafe {
        y.try_resize_in_place(&mut ptr, big.exact()).expect("grow");
        assert!(x.try_resize_in_place(&mut ptr, bad.exact()).is_err());
        assert!(a.try_resize(&mut ptr, bad.exact(), &[]).is_err());
        a.try_resize(&mut ptr, old.exact(), &[]).expect("shrink");
        assert_eq!(
            a.try_snapshot()
                .expect("live")
                .stats()
                .live_requested_bytes(),
            Some(8)
        );
        y.release(ptr);
    }
    let sample = a.snapshot_mut();
    assert_eq!(sample.stats().live_blocks(), Some(0));
    assert_eq!(sample.stats().live_requested_bytes(), Some(0));
    assert_eq!(sample.stats().peak_live_bytes(), Some(32));
    assert_eq!(sample.stats().failed_requests(), Some(0));
    assert_eq!(sample.resize_failures(), 1);
    assert_eq!(sample.in_place_resize_failures(), 1);
}

#[test]
fn separated_lane_high_water_marks_are_not_summed() {
    let model = ModelAllocator::new(ModelConfig {
        region_bytes: 128,
        max_alignment: 16,
        max_metadata_records: 4,
    })
    .expect("model");
    let stats = AtomicStats::<_, 2>::try_new(model, PeakMode::Exact).expect("stats");
    for (lane, bytes) in [(0, 32), (1, 64), (0, 16)] {
        let worker = stats.lane(lane).expect("worker");
        let spec = request(bytes, 8);
        let pointer = worker.try_allocate(spec.exact()).expect("allocated");
        // SAFETY: The only live owner belongs to this worker and exact request.
        unsafe { worker.release(pointer) };
    }
    let sample = stats.try_snapshot().expect("snapshot");
    assert_eq!(sample.stats().peak_live_bytes(), Some(64));
    assert_eq!(sample.stats().live_requested_bytes(), Some(0));
}

#[cfg(feature = "inspect-ext")]
#[test]
fn detail_busy_is_reported_without_hiding_children_or_retrying() {
    use allocx_core::{
        InspectNode,
        diagnostics::{Diagnostic, DiagnosticRequest, Reading, Reason},
    };
    use allocx_stats::diag::SNAPSHOT;
    use std::{sync::Barrier, thread::scope};

    struct Capture {
        count: usize,
        row: Option<Diagnostic>,
        node: Option<InspectNode>,
    }

    struct Paused(Barrier);
    // SAFETY: Always fails without publishing any block.
    unsafe impl Allocate for Paused {
        fn try_allocate(&self, _: AllocGoal) -> Result<LiveBlock, AllocError> {
            self.0.wait();
            self.0.wait();
            Err(AllocError::exhausted())
        }
    }
    // SAFETY: No successful allocation exists.
    unsafe impl Release for Paused {
        unsafe fn release(&self, _: LiveBlock) {}
    }
    impl Inspect for Paused {
        fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
            out.push_node("test::paused", None, parent, MemoryStats::default());
        }
    }
    let inner = Paused(Barrier::new(2));
    let a = AtomicStats::<_, 1>::try_new(&inner, PeakMode::Exact).expect("stats");
    let capture = || {
        let mut nodes = [None; 2];
        let mut details = [None];
        let mut counters = [None; 10];
        let mut out = InspectOutput::with_diagnostics(
            &mut nodes,
            &mut counters,
            &mut details,
            DiagnosticRequest::cheap(),
        )
        .expect("out");
        let report = out.capture(&a);
        Capture {
            count: report.nodes_written(),
            row: out.diagnostics()[0],
            node: out.nodes()[0],
        }
    };
    let busy = scope(|s| {
        let writer = s.spawn(|| a.try_allocate(request(8, 1).exact()).is_err());
        inner.0.wait();
        let result = capture();
        inner.0.wait();
        assert!(writer.join().expect("worker"));
        result
    });
    assert_eq!(busy.count, 2);
    let row = busy.row.expect("status");
    assert_eq!(row.def, &SNAPSHOT);
    assert_eq!(row.value, Reading::Unavailable(Reason::Busy));
    assert_eq!(busy.node.expect("node").stats().failed_requests(), None);
    let Capture { count, row, node } = capture();
    assert_eq!(count, 2);
    assert_eq!(row.expect("status").value, Reading::Exact(1));
    assert_eq!(node.expect("node").stats().failed_requests(), Some(1));
}
