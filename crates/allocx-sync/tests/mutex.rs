#![cfg(all(
    feature = "parking-mutex",
    target_has_atomic = "ptr",
    target_has_atomic = "32",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]

use core::{
    alloc::Layout,
    cell::{Cell, UnsafeCell},
    mem::MaybeUninit,
    ptr::{NonNull, addr_of_mut},
};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, InPlaceResize, Inspect, InspectNodeIndex,
    InspectOutput, LiveBlock, MemoryStats, MemoryStatsParts, Release, ResizeRange, Trim, TrimError,
    TrimReport, replace_via_copy, validate_resize_ranges,
};
use allocx_sync::{AllocMutex, FairAllocMutex, FairMutex, Mutex, MutexGuard};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    thread,
};

#[repr(align(16))]
struct Storage([MaybeUninit<u8>; 64]);

struct FixedAllocator {
    storage: Box<UnsafeCell<Storage>>,
    request: Cell<Option<AllocRequest>>,
}

impl FixedAllocator {
    fn new() -> Self {
        Self {
            storage: Box::new(UnsafeCell::new(Storage(
                [const { MaybeUninit::uninit() }; 64],
            ))),
            request: Cell::new(None),
        }
    }

    fn pointer(&self) -> *mut u8 {
        // SAFETY: The field is a live part of the fixed storage and remains at a stable address.
        unsafe { addr_of_mut!((*self.storage.get()).0).cast::<u8>() }
    }

    fn supports(&self, request: AllocRequest) -> bool {
        request.layout().size() <= 64 && request.layout().align() <= 16
    }
}

// SAFETY: The mutex serializes access to this single fixed allocation range.
unsafe impl Allocate for FixedAllocator {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        if !self.supports(request) {
            return Err(AllocError::unsupported_layout());
        }
        if self.request.get().is_some() {
            return Err(AllocError::exhausted());
        }
        let pointer = NonNull::new(self.pointer()).ok_or(AllocError::corrupt_state())?;
        self.request.set(Some(request));
        {
            // SAFETY: The fresh disjoint allocation meets the exact layout.
            Ok(unsafe { LiveBlock::issue(pointer, goal, goal.request().layout().size()) })
        }
    }
}

// SAFETY: The caller supplies the exact live request returned by this allocator.
unsafe impl Release for FixedAllocator {
    unsafe fn release(&self, current: LiveBlock) {
        let request = current.request();
        let pointer = current.pointer();

        if pointer.as_ptr() == self.pointer() && self.request.get() == Some(request) {
            self.request.set(None);
        }
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_resize_ranges(current, goal, ranges)?;
        let old = current.request();
        let new = goal.request();
        let pointer = current.pointer();

        if pointer.as_ptr() != self.pointer() || self.request.get() != Some(old) {
            return Err(AllocError::corrupt_state());
        }
        if !self.supports(new) {
            return Err(AllocError::unsupported_layout());
        }
        if ranges
            .iter()
            .any(|range| range.source_offset != range.destination_offset)
        {
            // SAFETY: The helper leaves the single live slot unchanged when a replacement cannot fit.
            return unsafe { replace_via_copy(self, current, goal, ranges) };
        }
        self.request.set(Some(new));
        // SAFETY: The unique slot now belongs to the new exact layout.
        *current = unsafe { LiveBlock::issue(pointer, goal, new.layout().size()) };
        Ok(())
    }
}

// SAFETY: This allocator accepts only address-preserving changes within its fixed range.
unsafe impl InPlaceResize for FixedAllocator {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
    ) -> Result<(), AllocError> {
        // SAFETY: The caller supplies the unique live block and exact current request.
        unsafe { self.try_resize(current, goal, &[]) }?;
        Ok(())
    }
}

// SAFETY: The allocator has no separately reclaimable backing storage.
unsafe impl Trim for FixedAllocator {
    fn try_trim(&mut self, _target_bytes: usize) -> Result<TrimReport, TrimError> {
        Ok(TrimReport::default())
    }
}

impl Inspect for FixedAllocator {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let request = self.request.get();
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_requested_bytes: request.map(|request| request.layout().size()),
            live_blocks: Some(usize::from(request.is_some())),
            retained_bytes: Some(64),
            ..MemoryStatsParts::default()
        });
        output.push_node("sync-test::FixedAllocator", None, parent, stats);
    }
}

fn request(size: usize) -> AllocRequest {
    let layout = Layout::from_size_align(size, 8).unwrap_or_else(|_| panic!("valid test layout"));
    AllocRequest::try_new(layout).unwrap_or_else(|_| panic!("nonzero test request"))
}

#[test]
fn mutex_guard_serializes_access_and_releases_during_unwind() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Mutex<Cell<usize>>>();
    fn assert_guard_sync<T: Sync>() {}
    assert_guard_sync::<MutexGuard<'static, usize>>();

    let mutex = Mutex::new(Cell::new(0));
    {
        let guard = mutex.lock();
        assert!(mutex.try_lock().is_none());
        guard.set(guard.get() + 1);
    }

    thread::scope(|scope| {
        for _ in 0..4 {
            let mutex = &mutex;
            scope.spawn(move || {
                for _ in 0..100 {
                    let guard = mutex.lock();
                    guard.set(guard.get() + 1);
                }
            });
        }
    });
    assert_eq!(mutex.lock().get(), 401);

    let result = catch_unwind(AssertUnwindSafe(|| {
        let _guard = mutex.lock();
        panic!("release guard during unwind");
    }));
    assert!(result.is_err());
    assert!(mutex.try_lock().is_some());
}

#[test]
fn mutex_forwards_core_capabilities_and_inspection() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<AllocMutex<FixedAllocator>>();

    let mutex = AllocMutex::new(FixedAllocator::new());
    let old = request(8);
    let new = request(16);
    let mut pointer = mutex
        .try_allocate(old.exact())
        .unwrap_or_else(|error| panic!("allocation failed: {error}"));
    // SAFETY: The pointer and exact old request came from this mutex's allocator domain.
    unsafe { mutex.try_resize(&mut pointer, new.exact(), &[]) }
        .unwrap_or_else(|error| panic!("resize failed: {error}"));
    // SAFETY: The resize returned this unique live block with the exact new request.
    unsafe { mutex.try_resize_in_place(&mut pointer, old.exact()) }
        .unwrap_or_else(|error| panic!("in-place resize failed: {error}"));
    // SAFETY: The block is released once with the exact request after in-place resize.
    unsafe { mutex.release(pointer) };

    let mut mutex = mutex;
    assert_eq!(mutex.try_trim(0), Ok(TrimReport::default()));

    let mut nodes = [None; 2];
    let mut counters = [None; 0];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    let report = output.capture(&mutex);
    assert_eq!(report.nodes_written(), 2);
    assert_eq!(
        output
            .nodes()
            .first()
            .and_then(Option::as_ref)
            .map(|node| node.component()),
        Some("allocx-sync::AllocMutex")
    );
    assert_eq!(
        output
            .nodes()
            .get(1)
            .and_then(Option::as_ref)
            .and_then(|node| node.stats().live_blocks()),
        Some(0)
    );
    assert_eq!(Mutex::new(7).into_inner(), 7);
    let fair = FairMutex::new(1);
    *fair.lock() = 2;
    assert_eq!(*fair.try_lock().expect("guard released"), 2);
}

#[test]
fn fair_mutex_uses_the_same_allocator_capability_contract() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<FairAllocMutex<FixedAllocator>>();

    let fair_mutex = FairAllocMutex::new(FixedAllocator::new());
    let original_request = request(8);
    let mut pointer = fair_mutex
        .try_allocate(original_request.exact())
        .unwrap_or_else(|error| panic!("allocation failed: {error}"));
    let resized_request = request(16);
    // SAFETY: The pointer and exact request came from the FairAllocMutex allocator domain.
    unsafe { fair_mutex.try_resize(&mut pointer, resized_request.exact(), &[]) }
        .unwrap_or_else(|error| panic!("resize failed: {error}"));
    // SAFETY: The resize returned this unique live block with the exact resized request.
    unsafe { fair_mutex.try_resize_in_place(&mut pointer, original_request.exact()) }
        .unwrap_or_else(|error| panic!("in-place resize failed: {error}"));
    // SAFETY: This block is released once with its exact post-resize request.
    unsafe { fair_mutex.release(pointer) };

    let mut fair_mutex = fair_mutex;
    assert_eq!(fair_mutex.try_trim(0), Ok(TrimReport::default()));
    let mut nodes = [None; 2];
    let mut counters = [None; 0];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    let report = output.capture(&fair_mutex);
    assert_eq!(report.nodes_written(), 2);
    assert_eq!(
        output
            .nodes()
            .first()
            .and_then(Option::as_ref)
            .map(|node| node.component()),
        Some("allocx-sync::FairAllocMutex")
    );
}

#[cfg(feature = "inspect-ext")]
#[test]
fn detail_profiles_are_local_and_readable_while_held() {
    use allocx_core::diagnostics::{DiagnosticRequest, Reading, Window};
    use allocx_sync::{
        ProfiledFairMutex, ProfiledMutex,
        lock_diag::{FAILED, GATE, LOCK, TRY},
    };
    let counts = |v: &dyn Inspect| {
        let mut nodes = [None];
        let mut fields = [None; 4];
        let defs = [LOCK, TRY, FAILED, GATE];
        let mut out = InspectOutput::with_diagnostics(
            &mut nodes,
            &mut [],
            &mut fields,
            DiagnosticRequest::selected(&defs),
        )
        .expect("out");
        out.capture(v);
        defs.map(|def| {
            out.diagnostics()
                .iter()
                .flatten()
                .find(|r| r.def == &def && r.window == Window::Independent)
                .expect("field")
                .value
        })
    };
    let first = ProfiledMutex::new(0);
    let second = ProfiledFairMutex::new(0);
    let guard = first.lock();
    assert!(first.try_lock().is_none());
    assert_eq!(
        counts(&first.view()),
        [
            Reading::Exact(1),
            Reading::Exact(1),
            Reading::Exact(1),
            Reading::Exact(0)
        ]
    );
    assert_eq!(
        counts(&first.view()),
        [
            Reading::Exact(1),
            Reading::Exact(1),
            Reading::Exact(1),
            Reading::Exact(0)
        ]
    );
    assert_eq!(counts(&second.view()), [Reading::Exact(0); 4]);
    drop(guard);
    let guard = second.lock();
    assert!(second.try_lock().is_none());
    assert_eq!(
        counts(&second.view()),
        [
            Reading::Exact(1),
            Reading::Exact(1),
            Reading::Exact(1),
            Reading::Exact(0)
        ]
    );
    drop(guard);
}

#[cfg(all(feature = "inspect-ext", not(miri)))]
#[test]
fn detail_contention_preserves_mutual_exclusion_and_distinguishes_failed_merges() {
    use allocx_core::diagnostics::{DiagnosticRequest, Reading};
    use allocx_sync::{
        ProfiledFairMutex, ProfiledMutex,
        lock_diag::{LOCK, TRY},
    };
    macro_rules! exercise {
        ($lock:ident) => {{
            let lock = $lock::new(0usize);
            let start = std::sync::Barrier::new(4);
            thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| {
                        start.wait();
                        for _ in 0..2048 {
                            *lock.lock() += 1;
                        }
                    });
                }
            });
            let mut nodes = [None];
            let mut detail = [None; 10];
            let mut o = InspectOutput::with_diagnostics(
                &mut nodes,
                &mut [],
                &mut detail,
                DiagnosticRequest::cheap(),
            )
            .expect("out");
            o.capture(&lock.view());
            let value = |def| {
                o.diagnostics()
                    .iter()
                    .flatten()
                    .find(|r| r.def == def)
                    .expect("counter")
                    .value
            };
            assert_eq!(value(&LOCK), Reading::Exact(8192));
            assert_eq!(value(&TRY), Reading::Exact(0));
            assert_eq!(lock.into_inner(), 8192);
        }};
    }
    exercise!(ProfiledMutex);
    exercise!(ProfiledFairMutex);
}

#[cfg(feature = "inspect-ext")]
#[test]
fn detail_allocator_lock_inspection_uses_an_unmetered_guard() {
    use allocx_core::diagnostics::{DiagnosticRequest, Reading};
    use allocx_sync::{ProfiledAllocMutex, ProfiledFairAllocMutex, lock_diag::LOCK};
    macro_rules! exercise {
        ($kind:ident) => {{
            let lock = $kind::new(FixedAllocator::new());
            let req = request(8);
            let p = lock.try_allocate(req.exact()).expect("live");
            for _ in 0..2 {
                let mut nodes = [None; 2];
                let mut detail = [None];
                let defs = [LOCK];
                let mut out = InspectOutput::with_diagnostics(
                    &mut nodes,
                    &mut [],
                    &mut detail,
                    DiagnosticRequest::selected(&defs),
                )
                .expect("out");
                assert_eq!(out.capture(&lock).nodes_written(), 2);
                assert_eq!(
                    out.diagnostics()[0].expect("calls").value,
                    Reading::Exact(1)
                );
                assert_eq!(
                    out.nodes()[1].expect("child").stats().live_blocks(),
                    Some(1)
                );
            }
            // SAFETY: Exact request and unique live block in this domain.
            unsafe { lock.release(p) };
        }};
    }
    exercise!(ProfiledAllocMutex);
    exercise!(ProfiledFairAllocMutex);
}
