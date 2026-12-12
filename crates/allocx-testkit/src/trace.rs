use std::{
    ptr::NonNull,
    sync::{Mutex, MutexGuard},
    vec::Vec,
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, InPlaceResize, Inspect, InspectNodeIndex, InspectOutput,
    MemoryStats, Release, ResizeRange, Trim, TrimError, TrimReport,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TraceData {
    Allocate {
        request: AllocRequest,
        result: Result<(), AllocError>,
    },
    Release {
        request: AllocRequest,
    },
    Resize {
        old: AllocRequest,
        new: AllocRequest,
        range_count: usize,
        result: Result<(), AllocError>,
    },
    InPlaceResize {
        old: AllocRequest,
        new: AllocRequest,
        result: Result<(), AllocError>,
    },
    Trim {
        target_bytes: usize,
        result: Result<TrimReport, TrimError>,
    },
}

/// One bounded trace event. It contains no payload or raw pointer address.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TraceEvent {
    /// An allocation attempt and its result.
    Allocate {
        /// Opaque monotonically increasing event number.
        sequence: u64,
        /// Exact byte request.
        request: AllocRequest,
        /// Allocation result without the returned address.
        result: Result<(), AllocError>,
    },
    /// A logical release using the original request.
    Release {
        /// Opaque monotonically increasing event number.
        sequence: u64,
        /// Exact byte request.
        request: AllocRequest,
    },
    /// A resize attempt and its result.
    Resize {
        /// Opaque monotonically increasing event number.
        sequence: u64,
        /// Original request.
        old: AllocRequest,
        /// New request.
        new: AllocRequest,
        /// Number of mapped byte ranges.
        range_count: usize,
        /// Resize result without an address.
        result: Result<(), AllocError>,
    },
    /// An address-preserving resize attempt.
    InPlaceResize {
        /// Opaque monotonically increasing event number.
        sequence: u64,
        /// Original request.
        old: AllocRequest,
        /// New request.
        new: AllocRequest,
        /// Resize result.
        result: Result<(), AllocError>,
    },
    /// A trim attempt with its exact partial-progress result.
    Trim {
        /// Opaque monotonically increasing event number.
        sequence: u64,
        /// Requested trim target.
        target_bytes: usize,
        /// Trim result and any completed progress.
        result: Result<TrimReport, TrimError>,
    },
}

/// A copied bounded trace and its overflow state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TraceSnapshot {
    /// Events recorded before the configured bound was reached.
    pub events: Vec<TraceEvent>,
    /// True when further events were dropped because the fixed trace was full.
    pub overflowed: bool,
}

struct TraceState {
    events: Vec<TraceEvent>,
    capacity: usize,
    next_sequence: u64,
    overflowed: bool,
}

impl TraceState {
    fn push(&mut self, data: TraceData) {
        if self.overflowed {
            return;
        }
        if self.events.len() >= self.capacity {
            self.overflowed = true;
            return;
        }
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);
        let event = match data {
            TraceData::Allocate { request, result } => TraceEvent::Allocate {
                sequence,
                request,
                result,
            },
            TraceData::Release { request } => TraceEvent::Release { sequence, request },
            TraceData::Resize {
                old,
                new,
                range_count,
                result,
            } => TraceEvent::Resize {
                sequence,
                old,
                new,
                range_count,
                result,
            },
            TraceData::InPlaceResize { old, new, result } => TraceEvent::InPlaceResize {
                sequence,
                old,
                new,
                result,
            },
            TraceData::Trim {
                target_bytes,
                result,
            } => TraceEvent::Trim {
                sequence,
                target_bytes,
                result,
            },
        };
        self.events.push(event);
    }
}

/// A transparent allocator wrapper with fixed-capacity, preallocated event storage.
pub struct TracingAllocator<A> {
    inner: A,
    state: Mutex<TraceState>,
}

impl<A> TracingAllocator<A> {
    /// Creates a trace buffer with room for at most `max_events` events.
    pub fn new(inner: A, max_events: usize) -> Result<Self, AllocError> {
        let mut events = Vec::new();
        events
            .try_reserve_exact(max_events)
            .map_err(|_| AllocError::exhausted())?;
        Ok(Self {
            inner,
            state: Mutex::new(TraceState {
                events,
                capacity: max_events,
                next_sequence: 0,
                overflowed: false,
            }),
        })
    }

    /// Returns the wrapped allocator after tracing is complete.
    pub fn into_inner(self) -> A {
        self.inner
    }

    /// Returns a fallibly allocated copy of the trace and its overflow flag.
    pub fn try_snapshot(&self) -> Result<TraceSnapshot, AllocError> {
        let state = self.state.lock().map_err(|_| AllocError::corrupt_state())?;
        let mut events = Vec::new();
        events
            .try_reserve_exact(state.events.len())
            .map_err(|_| AllocError::exhausted())?;
        events.extend_from_slice(&state.events);
        Ok(TraceSnapshot {
            events,
            overflowed: state.overflowed,
        })
    }

    /// Reports whether the event buffer filled. A poisoned trace lock is treated as overflow.
    pub fn is_overflowed(&self) -> bool {
        match self.state.lock() {
            Ok(state) => state.overflowed,
            Err(poisoned) => poisoned.into_inner().overflowed,
        }
    }

    fn locked_state(&self) -> MutexGuard<'_, TraceState> {
        match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn record(&self, data: TraceData) {
        self.locked_state().push(data);
    }
}

// SAFETY: The wrapped allocator enforces request, live-block, failure, initialization, and provenance
// contracts (C1–C4, C7, C11); the bounded trace storage is synchronized (C10).
unsafe impl<A: Allocate> Allocate for TracingAllocator<A> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let result = self.inner.try_allocate(request);
        self.record(TraceData::Allocate {
            request,
            result: result.map(|_| ()),
        });
        result
    }
}

// SAFETY: Release preserves the exact allocation domain and request (C5), while bounded trace
// writes neither allocate nor unwind and do not affect other live blocks (C6, C10).
unsafe impl<A: Release> Release for TracingAllocator<A> {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        // SAFETY: Caller preconditions and exact domain/request are unchanged (C5, C6).
        unsafe { self.inner.release(ptr, request) };
        self.record(TraceData::Release { request });
    }

    unsafe fn try_resize(
        &self,
        ptr: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: Caller preconditions and the complete range mapping pass unchanged to the inner.
        let result = unsafe { self.inner.try_resize(ptr, old, new, ranges) };
        self.record(TraceData::Resize {
            old,
            new,
            range_count: ranges.len(),
            result: result.map(|_| ()),
        });
        result
    }
}

// SAFETY: In-place resize forwards the exact owner and preserves the inner capability's address
// contract and synchronization behavior (C2–C5, C7, C8, C10, C11).
unsafe impl<A: InPlaceResize> InPlaceResize for TracingAllocator<A> {
    unsafe fn try_resize_in_place(
        &self,
        ptr: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<(), AllocError> {
        // SAFETY: Caller preconditions are unchanged by this transparent wrapper (C5, C8, C11).
        let result = unsafe { self.inner.try_resize_in_place(ptr, old, new) };
        self.record(TraceData::InPlaceResize { old, new, result });
        result
    }
}

// SAFETY: Trim delegates reclamation and live-block preservation to the inner allocator while
// retaining the same allocation-domain identity (C5, C9, C10).
unsafe impl<A: Trim> Trim for TracingAllocator<A> {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        let result = self.inner.try_trim(target_bytes);
        self.record(TraceData::Trim {
            target_bytes,
            result,
        });
        result
    }
}

impl<A: Inspect> Inspect for TracingAllocator<A> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let (events_recorded, overflowed) = {
            let state = self.locked_state();
            (state.events.len(), state.overflowed)
        };
        let Some(node) = output.push_node(
            "allocx-testkit::TracingAllocator",
            None,
            parent,
            MemoryStats::default(),
        ) else {
            return;
        };
        output.push_counter(
            node,
            "allocx-testkit::events_recorded",
            events_recorded,
            false,
        );
        output.push_counter(
            node,
            "allocx-testkit::trace_overflowed",
            usize::from(overflowed),
            false,
        );
        self.inner.inspect(output, Some(node));
    }
}

#[cfg(test)]
mod tests {
    use std::alloc::Layout;

    use allocx_core::{AllocRequest, Allocate, Release};

    use crate::{
        FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig, TraceEvent,
        TracingAllocator,
    };

    fn request() -> AllocRequest {
        let layout = match Layout::from_size_align(8, 8) {
            Ok(layout) => layout,
            Err(_) => panic!("test layout must be valid"),
        };
        match AllocRequest::try_new(layout) {
            Ok(request) => request,
            Err(_) => panic!("test request must be non-zero"),
        }
    }

    fn model() -> ModelAllocator {
        match ModelAllocator::new(ModelConfig {
            region_bytes: 64,
            max_alignment: 8,
            max_metadata_records: 4,
        }) {
            Ok(model) => model,
            Err(error) => panic!("model fixture creation failed: {error}"),
        }
    }

    #[test]
    fn trace_stops_recording_and_flags_overflow_at_capacity() {
        let allocator = match TracingAllocator::new(model(), 1) {
            Ok(allocator) => allocator,
            Err(error) => panic!("trace fixture creation failed: {error}"),
        };
        let req = request();
        let first = match allocator.try_allocate(req) {
            Ok(ptr) => ptr,
            Err(error) => panic!("allocation failed: {error}"),
        };
        let second = match allocator.try_allocate(req) {
            Ok(ptr) => ptr,
            Err(error) => panic!("second allocation failed: {error}"),
        };
        // SAFETY: Both allocations are uniquely owned and released with their exact requests (C5, C6).
        unsafe {
            allocator.release(first, req);
            allocator.release(second, req);
        }
        let snapshot = match allocator.try_snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => panic!("trace snapshot failed: {error}"),
        };
        assert!(snapshot.overflowed);
        assert_eq!(snapshot.events.len(), 1);
        assert!(matches!(
            snapshot.events.first(),
            Some(TraceEvent::Allocate { sequence: 0, .. })
        ));
    }

    #[test]
    fn trace_records_release_without_exposing_pointer_addresses() {
        let allocator = match TracingAllocator::new(model(), 2) {
            Ok(allocator) => allocator,
            Err(error) => panic!("trace fixture creation failed: {error}"),
        };
        let req = request();
        let ptr = match allocator.try_allocate(req) {
            Ok(ptr) => ptr,
            Err(error) => panic!("allocation failed: {error}"),
        };
        // SAFETY: The allocation is uniquely owned and released with its original request (C5, C6).
        unsafe { allocator.release(ptr, req) };
        let snapshot = match allocator.try_snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => panic!("trace snapshot failed: {error}"),
        };
        assert!(!snapshot.overflowed);
        assert_eq!(snapshot.events.len(), 2);
        assert!(matches!(
            snapshot.events.get(1),
            Some(TraceEvent::Release { sequence: 1, .. })
        ));
    }

    #[test]
    fn nested_wrappers_preserve_the_same_allocation_domain() {
        let fault = FaultInjectingAllocator::new(model(), None);
        let allocator = match TracingAllocator::new(fault, 2) {
            Ok(allocator) => allocator,
            Err(error) => panic!("trace fixture creation failed: {error}"),
        };
        let req = request();
        let ptr = match allocator.try_allocate(req) {
            Ok(ptr) => ptr,
            Err(error) => panic!("allocation failed: {error}"),
        };
        // SAFETY: The pointer is released through the exact nested wrapper domain that allocated it (C5, C6).
        unsafe { allocator.release(ptr, req) };
        let model = allocator.into_inner().into_inner();
        assert_eq!(model.inspect_stats().live_blocks(), Some(0));
    }
}
