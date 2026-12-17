use core::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use allocx_core::{
    AllocError, AllocGoal, Allocate, InPlaceResize, Inspect, InspectNodeIndex, InspectOutput,
    LiveBlock, MemoryStats, Release, Trim, TrimError, TrimReport,
};

/// A non-production wrapper that fails one selected allocation before forwarding it.
pub struct FaultInjectingAllocator<A> {
    inner: A,
    fail_on_request: Option<NonZeroUsize>,
    requests_seen: AtomicUsize,
    requests_saturated: AtomicBool,
}

impl<A> FaultInjectingAllocator<A> {
    /// Wraps `inner`; `fail_on_request` is one-based and fails before the selected forward call.
    pub const fn new(inner: A, fail_on_request: Option<NonZeroUsize>) -> Self {
        Self {
            inner,
            fail_on_request,
            requests_seen: AtomicUsize::new(0),
            requests_saturated: AtomicBool::new(false),
        }
    }

    /// Returns the wrapped allocator after the test is complete.
    pub fn into_inner(self) -> A {
        self.inner
    }

    /// Returns the saturated count of allocation requests observed by the wrapper.
    pub fn requests_seen(&self) -> usize {
        self.requests_seen.load(Ordering::Relaxed)
    }

    fn next_request_number(&self) -> usize {
        match self
            .requests_seen
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                Some(current.saturating_add(1))
            }) {
            Ok(previous) => {
                if previous == usize::MAX {
                    self.requests_saturated.store(true, Ordering::Relaxed);
                }
                previous.saturating_add(1)
            }
            Err(current) => current,
        }
    }
}

// SAFETY: Successful requests preserve the inner request and pointer guarantees (C1–C3, C7, C11).
// Injected errors happen before forwarding, so prior live blocks stay valid and no owner is lost (C4, C10).
unsafe impl<A: Allocate> Allocate for FaultInjectingAllocator<A> {
    fn try_allocate(&self, request: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request_number = self.next_request_number();
        if self.fail_on_request == NonZeroUsize::new(request_number) {
            return Err(AllocError::exhausted());
        }
        self.inner.try_allocate(request)
    }
}

// SAFETY: The wrapper delegates the exact pointer and request to the same allocation domain (C5).
// Release introduces no allocation or callback and cannot invalidate other blocks (C6, C10).
// The default resize deliberately re-enters the fault injector once.
unsafe impl<A: Release> Release for FaultInjectingAllocator<A> {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: The wrapper receives the caller's exact allocation-domain pointer and request (C5, C6).
        unsafe { self.inner.release(current) };
    }
}

// SAFETY: The wrapper forwards the same pointer, allocation domain, and requests, preserving the
// inner address, prefix, failure, and synchronization guarantees (C2–C5, C7, C8, C10, C11).
unsafe impl<A: InPlaceResize> InPlaceResize for FaultInjectingAllocator<A> {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
    ) -> Result<(), AllocError> {
        // SAFETY: Caller preconditions are unchanged by the transparent wrapper (C5, C8, C11).
        unsafe { self.inner.try_resize_in_place(current, next) }
    }
}

// SAFETY: Trimming is forwarded to the same inner domain, which preserves live blocks and partial
// progress reporting (C5, C9, C10).
unsafe impl<A: Trim> Trim for FaultInjectingAllocator<A> {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        self.inner.try_trim(target_bytes)
    }
}

impl<A: Inspect> Inspect for FaultInjectingAllocator<A> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let Some(node) = output.push_node(
            "allocx-testkit::FaultInjectingAllocator",
            None,
            parent,
            MemoryStats::default(),
        ) else {
            return;
        };
        output.push_counter(
            node,
            "allocx-testkit::requests_seen",
            self.requests_seen(),
            self.requests_saturated.load(Ordering::Relaxed),
        );
        self.inner.inspect(output, Some(node));
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroUsize;
    use std::alloc::Layout;

    use allocx_core::{AllocError, AllocRequest, Allocate, InspectOutput, Release};

    use crate::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

    #[test]
    fn injected_failure_does_not_change_inner_state_or_live_payload() {
        let model = match ModelAllocator::new(ModelConfig {
            region_bytes: 64,
            max_alignment: 8,
            max_metadata_records: 4,
        }) {
            Ok(model) => model,
            Err(error) => panic!("model fixture creation failed: {error}"),
        };
        let allocator = FaultInjectingAllocator::new(model, NonZeroUsize::new(2));
        let layout = match Layout::from_size_align(8, 8) {
            Ok(layout) => layout,
            Err(_) => panic!("test layout must be valid"),
        };
        let request = match AllocRequest::try_new(layout) {
            Ok(request) => request,
            Err(_) => panic!("test request must be non-zero"),
        };
        let live = match allocator.try_allocate(request.exact()) {
            Ok(ptr) => ptr,
            Err(error) => panic!("first allocation failed: {error}"),
        };
        // SAFETY: The exact request covers eight writable bytes uniquely owned by this test (C2, C5, C7, C11).
        unsafe {
            live.pointer()
                .as_ptr()
                .write_bytes(0x4D, request.layout().size())
        };
        assert_eq!(
            allocator
                .try_allocate(request.exact())
                .expect_err("operation must reject this request"),
            AllocError::exhausted()
        );
        assert_eq!(allocator.inner.inspect_stats().live_blocks(), Some(1));
        // SAFETY: The injected failure was not forwarded and the initialized block remains live (C4, C7).
        assert_eq!(unsafe { live.pointer().as_ptr().read() }, 0x4D);
        // SAFETY: This is the unique live allocation returned by the wrapped domain with this request (C5, C6).
        unsafe { allocator.release(live) };
        assert_eq!(allocator.inner.inspect_stats().live_blocks(), Some(0));
        assert_eq!(allocator.requests_seen(), 2);
    }

    #[test]
    fn inspection_keeps_fault_injector_and_inner_boundaries_separate() {
        let model = match ModelAllocator::new(ModelConfig {
            region_bytes: 64,
            max_alignment: 8,
            max_metadata_records: 4,
        }) {
            Ok(model) => model,
            Err(error) => panic!("model fixture creation failed: {error}"),
        };
        let allocator = FaultInjectingAllocator::new(model, None);
        let mut nodes = [None; 2];
        let mut counters = [None; 1];
        let mut output = match InspectOutput::new(&mut nodes, &mut counters) {
            Ok(output) => output,
            Err(_) => panic!("empty inspect buffers must be accepted"),
        };
        let report = output.capture(&allocator);
        assert_eq!(report.nodes_written(), 2);
        assert_eq!(
            output
                .nodes()
                .first()
                .and_then(Option::as_ref)
                .map(|node| node.component()),
            Some("allocx-testkit::FaultInjectingAllocator")
        );
        assert_eq!(
            output
                .nodes()
                .first()
                .and_then(Option::as_ref)
                .and_then(|node| node.stats().live_blocks()),
            None
        );
        assert_eq!(
            output
                .nodes()
                .get(1)
                .and_then(Option::as_ref)
                .and_then(|node| node.stats().live_blocks()),
            Some(0)
        );
        assert_eq!(
            output
                .counters()
                .first()
                .and_then(Option::as_ref)
                .map(|counter| counter.value()),
            Some(0)
        );
    }
}
