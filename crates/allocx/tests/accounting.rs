#![cfg(all(
    feature = "quota-stats-lanes",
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
    alloc::{GlobalAlloc, Layout, System},
    ptr::NonNull,
    sync::{
        Barrier,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    thread,
};

use allocx::{
    core::{
        AllocError, AllocGoal, AllocRequest, Allocate, ErrorFlags, Inspect, InspectNodeIndex,
        InspectOutput, LiveBlock, MemoryStats, Release,
    },
    quota::{QuotaLimits, ShardedQuota, Watermarks},
    stats::{AtomicStats, PeakMode, SnapshotError},
};

struct Heap;

struct Transfer(LiveBlock);

struct Pause {
    started: AtomicBool,
    resume: AtomicBool,
}

struct PausedHeap<'a> {
    gate: &'a Pause,
    pause_release: bool,
}

// SAFETY: Only moved to one new thread with exclusive ownership and a
// shared, thread-safe allocator; never shared or copied.
unsafe impl Send for Transfer {}

impl Transfer {
    unsafe fn finish(self, allocator: &impl Release, spec: AllocRequest) -> u8 {
        assert_eq!(self.0.request(), spec);
        // SAFETY: The caller transfers the sole initialized byte and exact owner.
        unsafe {
            let byte = self.0.pointer().read();
            allocator.release(self.0);
            byte
        }
    }
}

// SAFETY: This test delegates all valid nonempty requests to System.
unsafe impl Allocate for Heap {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        // SAFETY: Core request is a valid nonzero layout.
        let pointer = NonNull::new(unsafe { System.alloc(*request.layout()) })
            .ok_or_else(AllocError::exhausted)?;
        {
            // SAFETY: The fresh disjoint allocation meets the exact layout.
            Ok(unsafe { LiveBlock::issue(pointer, goal, goal.request().layout().size()) })
        }
    }
}

// SAFETY: The exact original request is passed to System.
unsafe impl Release for Heap {
    unsafe fn release(&self, current: LiveBlock) {
        let request = current.request();
        let pointer = current.pointer();

        // SAFETY: Sole owner allocated with this exact System layout.
        unsafe { System.dealloc(pointer.as_ptr(), *request.layout()) };
    }
}

impl Pause {
    fn suspend(&self) {
        if self.started.swap(true, SeqCst) {
            return;
        }
        while !self.resume.load(SeqCst) {
            thread::yield_now();
        }
    }
}

// SAFETY: Gate does not touch payload; Heap provides storage.
unsafe impl Allocate for PausedHeap<'_> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        if !self.pause_release {
            self.gate.suspend();
        }
        Heap.try_allocate(goal)
    }
}

// SAFETY: The gate pauses only after returning the unique owner to Heap.
unsafe impl Release for PausedHeap<'_> {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: Same unique owner and exact request.
        unsafe { Heap.release(current) };
        if self.pause_release {
            self.gate.suspend();
        }
    }
}

impl Inspect for PausedHeap<'_> {
    fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        out.push_node("test::PausedHeap", None, parent, MemoryStats::default());
    }
}

fn request() -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(64, 16).expect("layout")).expect("request")
}

fn marks() -> Watermarks {
    Watermarks::new(QuotaLimits::new(64, 1), QuotaLimits::new(128, 2))
}

#[test]
fn worker_handoff_moves_payload_and_both_ledgers_return_to_zero() {
    let q = ShardedQuota::<_, 2>::try_new(Heap, QuotaLimits::new(128, 2), marks()).expect("quota");
    let mut combined = AtomicStats::<_, 2>::try_new(q, PeakMode::Exact).expect("stats");
    assert!(combined.quota_lane(2).is_none());
    let spec = request();
    let ptr = combined
        .quota_lane(1)
        .expect("producer")
        .try_allocate(spec.exact())
        .expect("block");
    // SAFETY: First byte of the new exclusive allocation.
    unsafe { ptr.pointer().write(0xBA) };
    let owned = Transfer(ptr);
    let worker = combined.quota_lane(0).expect("consumer");
    let byte = thread::scope(|scope| {
        scope
            // SAFETY: Move the sole initialized owner to another lane of the same root.
            .spawn(move || unsafe { owned.finish(&worker, spec) })
            .join()
            .expect("worker")
    });
    assert_eq!(byte, 0xBA);
    assert_eq!(
        combined.snapshot_mut().stats().live_requested_bytes(),
        Some(0)
    );
    let all =
        AllocRequest::try_new(Layout::from_size_align(128, 16).expect("layout")).expect("request");
    let ptr = combined.try_allocate(all.exact()).expect("sweep");
    assert_eq!(
        combined
            .try_allocate(spec.exact())
            .expect_err("operation must reject this request"),
        AllocError::quota_exceeded()
    );
    let sample = combined.try_snapshot().expect("live");
    assert_eq!(
        sample.failed_category(ErrorFlags::quota_exceeded()),
        Some(1)
    );
    assert_eq!(sample.stats().live_blocks(), Some(1));
    assert_eq!(sample.stats().peak_live_bytes(), Some(128));
    // SAFETY: Full allocation owned here, with original request.
    unsafe { combined.release(ptr) };
}

#[test]
fn in_flight_debit_and_paused_release_exclude_readers_and_keep_the_budget_charged() {
    for pause_release in [true, false] {
        let gate = Pause {
            started: AtomicBool::new(false),
            resume: AtomicBool::new(false),
        };
        let inner = PausedHeap {
            gate: &gate,
            pause_release,
        };
        let quota =
            ShardedQuota::<_, 2>::try_new(inner, QuotaLimits::new(64, 1), Watermarks::global())
                .expect("quota");
        let stats = AtomicStats::<_, 2>::try_new(quota, PeakMode::Off).expect("stats");
        let spec = request();
        thread::scope(|scope| {
            let lane = stats.quota_lane(1).expect("lane");
            let writer = scope.spawn(move || {
                let ptr = lane.try_allocate(spec.exact()).expect("first");
                // SAFETY: Only this worker owns the live block.
                unsafe { lane.release(ptr) };
            });
            while !gate.started.load(SeqCst) {
                thread::yield_now();
            }
            let conflict = stats.try_snapshot();
            let second = stats.try_allocate(spec.exact());
            let mut nodes = [None; 3];
            let mut counters = [None; 8];
            let mut output = InspectOutput::new(&mut nodes, &mut counters).expect("buffers");
            let report = output.capture(&stats);
            gate.resume.store(true, SeqCst);
            writer.join().expect("writer");
            assert_eq!(conflict, Err(SnapshotError::Busy));
            assert_eq!(
                second.expect_err("operation must reject this request"),
                AllocError::quota_exceeded()
            );
            assert_eq!(report.nodes_written(), 3);
            for node in output.nodes().iter().take(2).flatten() {
                assert_eq!(node.stats().live_blocks(), None);
            }
            assert_eq!(
                output
                    .counters()
                    .iter()
                    .flatten()
                    .filter(|c| c.name().ends_with("snapshot_available") && c.value() == 0)
                    .count(),
                2
            );
        });
        let sample = stats.try_snapshot().expect("idle");
        assert_eq!(sample.stats().live_requested_bytes(), Some(0));
        assert_eq!(sample.stats().failed_requests(), Some(1));
    }
}

#[test]
fn parallel_pressure_and_shared_lanes_never_report_a_mixed_or_oversubscribed_sample() {
    let quota =
        ShardedQuota::<_, 3>::try_new(Heap, QuotaLimits::new(128, 2), marks()).expect("quota");
    let combined = AtomicStats::<_, 3>::try_new(quota, PeakMode::Off).expect("stats");
    let spec = request();
    let start = Barrier::new(5);
    let count = if cfg!(miri) { 3 } else { 2000 };
    thread::scope(|scope| {
        for i in 0..4 {
            let out = combined.quota_lane(i % 3).expect("lane");
            let back = combined.quota_lane((i + 1) % 3).expect("other");
            let barrier = &start;
            scope.spawn(move || {
                barrier.wait();
                for _ in 0..count {
                    match out.try_allocate(spec.exact()) {
                        Ok(ptr) => {
                            // SAFETY: This unique owner remains in the same root and keeps the exact request.
                            unsafe {
                                ptr.pointer().write(0xAB);
                                back.release(ptr)
                            };
                        }
                        Err(error) => assert_eq!(error, AllocError::quota_exceeded()),
                    }
                }
            });
        }
        start.wait();
        for _ in 0..count {
            if let Ok(sample) = combined.try_snapshot() {
                let bytes = sample.stats().live_requested_bytes().expect("bytes");
                let blocks = sample.stats().live_blocks().expect("blocks");
                assert_eq!(bytes, blocks * 64);
                assert!(blocks <= 2);
            }
        }
    });
    assert_eq!(
        combined
            .try_snapshot()
            .expect("empty")
            .stats()
            .live_blocks(),
        Some(0)
    );
}

#[test]
fn both_roots_can_be_checked_and_initialized_in_static_storage() {
    type Domain = AtomicStats<ShardedQuota<Heap, 2>, 2>;
    static DOMAIN: Domain = {
        let quota = match ShardedQuota::try_new(Heap, QuotaLimits::new(64, 1), Watermarks::global())
        {
            Ok(root) => root,
            Err(_) => panic!("invalid quota"),
        };
        match AtomicStats::try_new(quota, PeakMode::Off) {
            Ok(root) => root,
            Err(_) => panic!("invalid stats"),
        }
    };
    let spec = request();
    let pointer = DOMAIN.try_allocate(spec.exact()).expect("full allowance");
    assert_eq!(
        DOMAIN
            .try_snapshot()
            .expect("snapshot")
            .stats()
            .live_blocks(),
        Some(1)
    );
    // SAFETY: This same static root owns the only live allocation.
    unsafe { DOMAIN.quota_lane(1).expect("other").release(pointer) };
    assert_eq!(
        DOMAIN.try_snapshot().expect("empty").stats().live_blocks(),
        Some(0)
    );
}
