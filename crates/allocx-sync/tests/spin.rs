use core::{
    alloc::Layout,
    cell::{Cell, UnsafeCell},
    mem::MaybeUninit,
    ptr::NonNull,
};
use std::{
    alloc::{alloc, dealloc},
    hint::spin_loop,
    thread,
};

use allocx_core::{
    AllocError, AllocErrorKind, AllocRequest, Allocate, InPlaceResize, Inspect, InspectNodeIndex,
    InspectOutput, MemoryStats, MemoryStatsParts, Release, ResizeRange, Trim, TrimError,
    TrimReport,
};
use allocx_sync::SpinLock;
use allocx_testkit::{AllocatorFactory, ConformanceOptions, ConformanceRunner};

#[repr(align(16))]
struct Storage([MaybeUninit<u8>; 64]);

struct SystemAllocator;

struct SpinFactory;

impl AllocatorFactory for SpinFactory {
    type Allocator = SpinLock<SystemAllocator>;

    fn create(&mut self) -> Result<Self::Allocator, AllocError> {
        Ok(SpinLock::new(SystemAllocator))
    }

    fn supports(&self, layout: Layout) -> bool {
        layout.size() <= 4096 && layout.align() <= 4096
    }
}

struct Leaf {
    storage: UnsafeCell<Storage>,
    request: Cell<Option<AllocRequest>>,
}

impl Leaf {
    fn new() -> Self {
        Self {
            storage: UnsafeCell::new(Storage([const { MaybeUninit::uninit() }; 64])),
            request: Cell::new(None),
        }
    }
}

// SAFETY: All accesses to the single stable range go through the outer SpinLock in this fixture.
unsafe impl Allocate for Leaf {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        if request.layout().size() > 64 || request.layout().align() > 16 {
            return Err(AllocError::unsupported_layout());
        }
        if self.request.get().is_some() {
            return Err(AllocError::exhausted());
        }
        let pointer = unsafe { (*self.storage.get()).0.as_mut_ptr().cast::<u8>() };
        let pointer = NonNull::new(pointer).ok_or(AllocError::corrupt_state())?;
        self.request.set(Some(request));
        Ok(pointer)
    }
}

// SAFETY: The test-only system allocator returns disjoint blocks for each valid Layout.
unsafe impl Allocate for SystemAllocator {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: AllocRequest contains a valid non-zero Layout.
        let pointer = unsafe { alloc(*request.layout()) };
        NonNull::new(pointer).ok_or(AllocError::exhausted())
    }
}

// SAFETY: The testkit releases each live block with the exact request used for allocation.
unsafe impl Release for SystemAllocator {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The testkit provides this allocator's exact live allocation and Layout.
        unsafe { dealloc(pointer.as_ptr(), *request.layout()) };
    }
}

// SAFETY: The outer lock serializes the exact pointer/request validation and live-state update.
unsafe impl Release for Leaf {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        let expected = unsafe { (*self.storage.get()).0.as_mut_ptr().cast::<u8>() };
        if pointer.as_ptr() == expected && self.request.get() == Some(request) {
            self.request.set(None);
        }
    }

    unsafe fn try_resize(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        let expected = unsafe { (*self.storage.get()).0.as_mut_ptr().cast::<u8>() };
        if pointer.as_ptr() != expected || self.request.get() != Some(old) {
            return Err(AllocError::corrupt_state());
        }
        if new.layout().size() > 64 || new.layout().align() > 16 {
            return Err(AllocError::unsupported_layout());
        }
        if ranges
            .iter()
            .any(|range| range.source_offset != range.destination_offset)
        {
            // SAFETY: The helper preserves the old fixed slot if a replacement cannot fit.
            return unsafe { self.try_resize_via_allocate_copy_release(pointer, old, new, ranges) };
        }
        self.request.set(Some(new));
        Ok(pointer)
    }
}

// SAFETY: Accepted in-place requests stay within the same fixed range and preserve the pointer.
unsafe impl InPlaceResize for Leaf {
    unsafe fn try_resize_in_place(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<(), AllocError> {
        // SAFETY: The same exact validation and bounds as moving resize apply here.
        unsafe { self.try_resize(pointer, old, new, &[]) }?;
        Ok(())
    }
}

// SAFETY: The fixed leaf has no independently reclaimable storage and leaves all live blocks alone.
unsafe impl Trim for Leaf {
    fn try_trim(&mut self, _target_bytes: usize) -> Result<TrimReport, TrimError> {
        Ok(TrimReport::default())
    }
}

impl Inspect for Leaf {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let request = self.request.get();
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_requested_bytes: request.map(|request| request.layout().size()),
            live_blocks: Some(usize::from(request.is_some())),
            retained_bytes: Some(64),
            ..MemoryStatsParts::default()
        });
        output.push_node("sync-test::Leaf", None, parent, stats);
    }
}

fn request(size: usize) -> AllocRequest {
    let layout = Layout::from_size_align(size, 8).unwrap_or_else(|_| panic!("valid test layout"));
    AllocRequest::try_new(layout).unwrap_or_else(|_| panic!("nonzero test request"))
}

#[test]
fn spin_lock_serializes_allocations_and_forwards_optional_capabilities() {
    fn assert_thread_safe<T: Send + Sync>() {}
    assert_thread_safe::<SpinLock<Leaf>>();

    let lock = SpinLock::new(Leaf::new());
    thread::scope(|scope| {
        for _ in 0..4 {
            let lock = &lock;
            scope.spawn(move || {
                for _ in 0..100 {
                    let request = request(8);
                    let pointer = loop {
                        match lock.try_allocate(request) {
                            Ok(pointer) => break pointer,
                            Err(error) if error.kind() == AllocErrorKind::Exhausted => spin_loop(),
                            Err(error) => panic!("locked allocation failed: {error}"),
                        }
                    };
                    // SAFETY: The lock returned the unique live range for this thread's request.
                    unsafe { pointer.as_ptr().write_bytes(0x36, 8) };
                    // SAFETY: The exact pointer and request are released through the same lock.
                    unsafe { lock.release(pointer, request) };
                }
            });
        }
    });

    let old = request(8);
    let new = request(16);
    let pointer = lock
        .try_allocate(old)
        .unwrap_or_else(|error| panic!("allocation failed: {error}"));
    // SAFETY: The live block and exact requests are forwarded through the lock.
    let pointer = unsafe { lock.try_resize(pointer, old, new, &[]) }
        .unwrap_or_else(|error| panic!("locked resize failed: {error}"));
    // SAFETY: The unique resized block is passed unchanged to the inner address-preserving capability.
    unsafe { lock.try_resize_in_place(pointer, new, old) }
        .unwrap_or_else(|error| panic!("locked in-place resize failed: {error}"));
    // SAFETY: The same block is released once with its post-resize request.
    unsafe { lock.release(pointer, old) };

    let mut nodes = [None; 2];
    let mut counters = [None; 0];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    let report = output.capture(&lock);
    assert_eq!(report.nodes_written(), 2);
    assert_eq!(
        output
            .nodes()
            .first()
            .and_then(Option::as_ref)
            .map(|node| node.component()),
        Some("allocx-sync::SpinLock")
    );
    assert_eq!(
        output
            .nodes()
            .get(1)
            .and_then(Option::as_ref)
            .and_then(|node| node.stats().live_blocks()),
        Some(0)
    );
    let mut lock = lock;
    assert_eq!(lock.try_trim(0), Ok(TrimReport::default()));
}

#[test]
fn passes_allocx_testkit_allocation_and_release_conformance() {
    let options = ConformanceOptions {
        seed: 0x5A17,
        steps: 128,
        max_live_blocks: 8,
        max_request_size: 128,
        max_alignment: 64,
    };
    let mut runner = ConformanceRunner::new(SpinFactory, options);
    let report = runner.run();
    assert_eq!(report.cases_run, report.cases_passed);
    assert!(report.failures.is_empty());
    assert!(report.skipped_cases.is_empty());
}

#[cfg(all(feature = "inspect-ext", target_has_atomic = "ptr"))]
#[test]
fn detail_spin_payload_inspection_does_not_meter_itself() {
    use allocx_core::diagnostics::{DiagnosticRequest, Reading};
    use allocx_sync::{ProfiledSpinLock, spin_diag};
    let lock = ProfiledSpinLock::new(Leaf::new());
    let req = request(8);
    let pointer = lock.try_allocate(req).expect("block");
    for _ in 0..2 {
        let mut nodes = [None; 2];
        let mut detail = [None; 3];
        let mut o = InspectOutput::with_diagnostics(
            &mut nodes,
            &mut [],
            &mut detail,
            DiagnosticRequest::cheap(),
        )
        .expect("out");
        assert_eq!(o.capture(&lock).nodes_written(), 2);
        let calls = o
            .diagnostics()
            .iter()
            .flatten()
            .find(|r| r.def == &spin_diag::LOCK)
            .expect("calls");
        assert_eq!(calls.value, Reading::Exact(1));
    }
    // SAFETY: Same live address and exact request.
    unsafe { lock.release(pointer, req) };
}
