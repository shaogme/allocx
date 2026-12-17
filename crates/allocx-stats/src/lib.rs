//! Exact local allocation counters around an explicit allocator.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(all(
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
mod atomic;

#[cfg(all(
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
pub use atomic::{AtomicSnapshot, AtomicStats, PeakMode, SnapshotError, StatsInitError, StatsLane};

use core::{cell::Cell, ptr::NonNull};

use allocx_core::{
    AllocError, AllocRequest, Allocate, ErrorFlags, InPlaceResize, Inspect, InspectNodeIndex,
    InspectOutput, MemoryStats, MemoryStatsParts, Release, ResizeRange, Trim, TrimError,
    TrimReport,
    grant::{GrantEndpoint, GrantGoal, RawGrant},
};

use errors::ERROR_COUNTER_SPECS;

mod errors {
    use allocx_core::ErrorFlags;

    #[derive(Clone, Copy)]
    pub(super) struct ErrorCounterSpec {
        pub(super) flag: ErrorFlags,
        pub(super) name: &'static str,
    }

    pub(super) const ERROR_COUNTER_SPECS: [ErrorCounterSpec; 7] = [
        ErrorCounterSpec {
            flag: ErrorFlags::EXHAUSTED,
            name: "allocx-stats::failed_exhausted",
        },
        ErrorCounterSpec {
            flag: ErrorFlags::UNSUPPORTED_LAYOUT,
            name: "allocx-stats::failed_unsupported_layout",
        },
        ErrorCounterSpec {
            flag: ErrorFlags::QUOTA_EXCEEDED,
            name: "allocx-stats::failed_quota_exceeded",
        },
        ErrorCounterSpec {
            flag: ErrorFlags::METADATA_EXHAUSTED,
            name: "allocx-stats::failed_metadata_exhausted",
        },
        ErrorCounterSpec {
            flag: ErrorFlags::WOULD_BLOCK,
            name: "allocx-stats::failed_would_block",
        },
        ErrorCounterSpec {
            flag: ErrorFlags::CORRUPT_STATE,
            name: "allocx-stats::failed_corrupt_state",
        },
        ErrorCounterSpec {
            flag: ErrorFlags::BACKEND,
            name: "allocx-stats::failed_backend",
        },
    ];
}

/// Accessible bytes across ordinary and grant owners. These are independent
/// diagnostics, never an admission budget or a claim about physical storage.
/// Disabled or saturated readings are unavailable, not zero.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AccessSnapshot {
    /// Sum of authorized byte counts; ordinary blocks contribute their request.
    pub live_bytes: Option<usize>,
    /// Extra bytes beyond exact requests.
    pub slack_bytes: Option<usize>,
    /// High water mark for authorized bytes.
    pub peak_bytes: Option<usize>,
}

#[derive(Clone, Copy)]
struct StatsState {
    access: AccessSnapshot,
    live_bytes: usize,
    live_blocks: usize,
    peak_live_bytes: usize,
    failed_requests: usize,
    failed_categories: [usize; 7],
    resize_failures: usize,
    in_place_resize_failures: usize,
    trim_failures: usize,
    live_bytes_saturated: bool,
    live_blocks_saturated: bool,
    peak_saturated: bool,
    failed_requests_saturated: bool,
    failed_categories_saturated: [bool; 7],
    resize_failures_saturated: bool,
    in_place_resize_failures_saturated: bool,
    trim_failures_saturated: bool,
}

/// A wrapper that records exact local live requests and named operation failures.
pub struct Stats<A: Release> {
    inner: A,
    state: Cell<StatsState>,
}

impl StatsState {
    const fn empty() -> Self {
        Self {
            live_bytes: 0,
            access: AccessSnapshot {
                live_bytes: Some(0),
                slack_bytes: Some(0),
                peak_bytes: Some(0),
            },
            live_blocks: 0,
            peak_live_bytes: 0,
            failed_requests: 0,
            failed_categories: [0; 7],
            resize_failures: 0,
            in_place_resize_failures: 0,
            trim_failures: 0,
            live_bytes_saturated: false,
            live_blocks_saturated: false,
            peak_saturated: false,
            failed_requests_saturated: false,
            failed_categories_saturated: [false; 7],
            resize_failures_saturated: false,
            in_place_resize_failures_saturated: false,
            trim_failures_saturated: false,
        }
    }

    fn increment(value: &mut usize, saturated: &mut bool) {
        let (next, overflowed) = value.overflowing_add(1);
        *value = if overflowed { usize::MAX } else { next };
        *saturated |= overflowed;
    }

    fn add_live(&mut self, bytes: usize) {
        if !self.live_bytes_saturated {
            let (next, overflowed) = self.live_bytes.overflowing_add(bytes);
            self.live_bytes = if overflowed { usize::MAX } else { next };
            self.live_bytes_saturated |= overflowed;
        }
        Self::increment(&mut self.live_blocks, &mut self.live_blocks_saturated);
        if !self.peak_saturated {
            if self.live_bytes_saturated {
                self.peak_live_bytes = usize::MAX;
                self.peak_saturated = true;
            } else {
                self.peak_live_bytes = self.peak_live_bytes.max(self.live_bytes);
            }
        }
    }

    fn release_live(&mut self, bytes: usize) {
        if !self.live_bytes_saturated {
            self.live_bytes -= bytes;
        }
        if !self.live_blocks_saturated {
            self.live_blocks -= 1;
        }
    }

    fn resize_live(&mut self, old_bytes: usize, new_bytes: usize) {
        if !self.live_bytes_saturated {
            self.live_bytes -= old_bytes;
            let (next, overflowed) = self.live_bytes.overflowing_add(new_bytes);
            self.live_bytes = if overflowed { usize::MAX } else { next };
            self.live_bytes_saturated |= overflowed;
        }
        if !self.peak_saturated {
            if self.live_bytes_saturated {
                self.peak_live_bytes = usize::MAX;
                self.peak_saturated = true;
            } else {
                self.peak_live_bytes = self.peak_live_bytes.max(self.live_bytes);
            }
        }
    }

    fn access_change(&mut self, before: usize, after: usize) {
        let current = self
            .access
            .live_bytes
            .and_then(|n| n.checked_sub(before))
            .and_then(|n| n.checked_add(after));
        self.access.live_bytes = current;
        self.access.peak_bytes = self.access.peak_bytes.zip(current).map(|(p, n)| p.max(n));
        self.access.slack_bytes = current.and_then(|n| n.checked_sub(self.live_bytes));
    }

    fn core_saturated(self) -> bool {
        self.live_bytes_saturated
            || self.live_blocks_saturated
            || self.peak_saturated
            || self.failed_requests_saturated
            || self.resize_failures_saturated
            || self.in_place_resize_failures_saturated
            || self.trim_failures_saturated
            || self
                .failed_categories_saturated
                .into_iter()
                .any(|saturated| saturated)
    }

    fn record_error_categories(&mut self, flags: ErrorFlags) {
        for (spec, (value, saturated)) in ERROR_COUNTER_SPECS.iter().zip(
            self.failed_categories
                .iter_mut()
                .zip(self.failed_categories_saturated.iter_mut()),
        ) {
            if flags.contains(spec.flag) {
                Self::increment(value, saturated);
            }
        }
    }
}

impl<A: Release> Stats<A> {
    /// Wraps an allocator with single-threaded local counters.
    pub const fn new(inner: A) -> Self {
        Self {
            inner,
            state: Cell::new(StatsState::empty()),
        }
    }

    /// Independent local access accounting. Does not affect Inspect totals.
    pub fn access_snapshot(&self) -> AccessSnapshot {
        self.state.get().access
    }

    /// Returns the wrapped allocator.
    pub const fn inner(&self) -> &A {
        &self.inner
    }
}

// SAFETY: Successful allocations update local live counters, and failed allocation attempts do
// not change the inner allocator's pre-existing blocks.
unsafe impl<A: Release> Allocate for Stats<A> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        match self.inner.try_allocate(request) {
            Ok(pointer) => {
                let mut state = self.state.get();
                state.add_live(request.layout().size());
                state.access_change(0, request.layout().size());
                self.state.set(state);
                Ok(pointer)
            }
            Err(error) => {
                let mut state = self.state.get();
                StatsState::increment(
                    &mut state.failed_requests,
                    &mut state.failed_requests_saturated,
                );
                state.record_error_categories(error.flags());
                self.state.set(state);
                Err(error)
            }
        }
    }
}

// SAFETY: The exact owner and request are released in the wrapped domain before local counters
// remove that request from the live totals.
unsafe impl<A: Release> Release for Stats<A> {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller's release preconditions apply unchanged to the inner allocator.
        unsafe { self.inner.release(pointer, request) };
        let mut state = self.state.get();
        state.release_live(request.layout().size());
        state.access_change(request.layout().size(), 0);
        self.state.set(state);
    }

    unsafe fn try_resize(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: The caller's unique owner and complete range mapping are forwarded unchanged.
        match unsafe { self.inner.try_resize(pointer, old, new, ranges) } {
            Ok(pointer) => {
                let mut state = self.state.get();
                state.resize_live(old.layout().size(), new.layout().size());
                state.access_change(old.layout().size(), new.layout().size());
                self.state.set(state);
                Ok(pointer)
            }
            Err(error) => {
                let mut state = self.state.get();
                StatsState::increment(
                    &mut state.resize_failures,
                    &mut state.resize_failures_saturated,
                );
                self.state.set(state);
                Err(error)
            }
        }
    }
}

// SAFETY: One outer event per operation. The original grant and mapping
// are forwarded intact; diagnostic state cannot reject a committed move.
unsafe impl<A: GrantEndpoint> GrantEndpoint for Stats<A> {
    unsafe fn try_allocate_grant(&self, goal: GrantGoal) -> Result<RawGrant, AllocError> {
        // SAFETY: Same domain and exact grant, no intermediate publication.
        let result = unsafe { self.inner.try_allocate_grant(goal) };
        let mut state = self.state.get();
        match &result {
            Ok(current) => {
                state.add_live(current.request().layout().size());
                state.access_change(0, current.granted_len());
            }
            Err(error) => {
                StatsState::increment(
                    &mut state.failed_requests,
                    &mut state.failed_requests_saturated,
                );
                state.record_error_categories(error.flags());
            }
        }
        self.state.set(state);
        result
    }

    unsafe fn release_grant(&self, current: RawGrant) {
        let request = current.request();
        let before = current.granted_len();
        // SAFETY: Consume this record once on the original endpoint.
        unsafe { self.inner.release_grant(current) };
        let mut state = self.state.get();
        state.release_live(request.layout().size());
        state.access_change(before, 0);
        self.state.set(state);
    }

    unsafe fn try_resize_grant(
        &self,
        current: &mut RawGrant,
        goal: GrantGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        let old = current.request();
        let before = current.granted_len();
        // SAFETY: The inner endpoint owns the complete transaction.
        let result = unsafe { self.inner.try_resize_grant(current, goal, ranges) };
        let mut state = self.state.get();
        if result.is_ok() {
            state.resize_live(old.layout().size(), current.request().layout().size());
            state.access_change(before, current.granted_len());
        } else {
            StatsState::increment(
                &mut state.resize_failures,
                &mut state.resize_failures_saturated,
            );
        }
        self.state.set(state);
        result
    }
}

// SAFETY: Local request accounting changes only after the inner address-preserving operation succeeds.
unsafe impl<A: InPlaceResize> InPlaceResize for Stats<A> {
    unsafe fn try_resize_in_place(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<(), AllocError> {
        // SAFETY: The caller's unique owner and exact request are forwarded unchanged.
        match unsafe { self.inner.try_resize_in_place(pointer, old, new) } {
            Ok(()) => {
                let mut state = self.state.get();
                state.resize_live(old.layout().size(), new.layout().size());
                state.access_change(old.layout().size(), new.layout().size());
                self.state.set(state);
                Ok(())
            }
            Err(error) => {
                let mut state = self.state.get();
                StatsState::increment(
                    &mut state.in_place_resize_failures,
                    &mut state.in_place_resize_failures_saturated,
                );
                self.state.set(state);
                Err(error)
            }
        }
    }
}

// SAFETY: The inner trim report is forwarded exactly; trimming does not change live client requests.
unsafe impl<A: Trim> Trim for Stats<A> {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        match self.inner.try_trim(target_bytes) {
            Ok(report) => Ok(report),
            Err(error) => {
                let mut state = self.state.get();
                StatsState::increment(&mut state.trim_failures, &mut state.trim_failures_saturated);
                self.state.set(state);
                Err(error)
            }
        }
    }
}

impl<A: Inspect + Release> Inspect for Stats<A> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let state = self.state.get();
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_requested_bytes: Some(state.live_bytes),
            live_blocks: Some(state.live_blocks),
            peak_live_bytes: Some(state.peak_live_bytes),
            failed_requests: Some(state.failed_requests),
            counters_saturated: state.core_saturated(),
            ..MemoryStatsParts::default()
        });
        let Some(node) = output.push_node("allocx-stats::Stats", None, parent, stats) else {
            return;
        };
        output.push_counter(
            node,
            "allocx-stats::resize_failures",
            state.resize_failures,
            state.resize_failures_saturated,
        );
        output.push_counter(
            node,
            "allocx-stats::in_place_resize_failures",
            state.in_place_resize_failures,
            state.in_place_resize_failures_saturated,
        );
        output.push_counter(
            node,
            "allocx-stats::trim_failures",
            state.trim_failures,
            state.trim_failures_saturated,
        );
        for (spec, (value, saturated)) in ERROR_COUNTER_SPECS.iter().zip(
            state
                .failed_categories
                .iter()
                .zip(state.failed_categories_saturated.iter()),
        ) {
            output.push_counter(node, spec.name, *value, *saturated);
        }
        self.inner.inspect(output, Some(node));
    }
}

#[cfg(test)]
struct StatsInspectAllocator;

// SAFETY: This fixture never returns a pointer or creates a live allocation.
#[cfg(test)]
unsafe impl Allocate for StatsInspectAllocator {
    fn try_allocate(&self, _request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        Err(AllocError::exhausted())
    }
}

// SAFETY: This fixture never returns a pointer that could be released.
#[cfg(test)]
unsafe impl Release for StatsInspectAllocator {
    unsafe fn release(&self, _pointer: NonNull<u8>, _request: AllocRequest) {}
}

#[cfg(test)]
impl Inspect for StatsInspectAllocator {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        output.push_node(
            "allocx-stats::StatsInspectAllocator",
            None,
            parent,
            MemoryStats::default(),
        );
    }
}

#[cfg(test)]
#[test]
fn error_category_counters_saturate_independently() {
    let mut state = StatsState::empty();
    state.failed_categories = [usize::MAX, 0, 0, 0, 0, 0, 0];
    state.record_error_categories(ErrorFlags::EXHAUSTED.union(ErrorFlags::QUOTA_EXCEEDED));
    assert_eq!(state.failed_categories.first(), Some(&usize::MAX));
    assert_eq!(state.failed_categories.get(2), Some(&1));
    assert_eq!(state.failed_categories_saturated.first(), Some(&true));
    assert_eq!(state.failed_categories_saturated.get(2), Some(&false));
    assert!(state.core_saturated());
}

#[cfg(test)]
#[test]
fn operation_failure_saturation_is_included_in_the_core_summary() {
    let mut state = StatsState::empty();
    state.resize_failures_saturated = true;
    assert!(state.core_saturated());

    let mut state = StatsState::empty();
    state.in_place_resize_failures_saturated = true;
    assert!(state.core_saturated());

    let mut state = StatsState::empty();
    state.trim_failures_saturated = true;
    assert!(state.core_saturated());
}

#[cfg(test)]
#[test]
fn operation_failure_saturation_is_reported_by_inspect() {
    let allocator = Stats::new(StatsInspectAllocator);
    let mut state = allocator.state.get();
    state.resize_failures = usize::MAX;
    state.resize_failures_saturated = true;
    state.in_place_resize_failures = usize::MAX;
    state.in_place_resize_failures_saturated = true;
    state.trim_failures = usize::MAX;
    state.trim_failures_saturated = true;
    allocator.state.set(state);

    let mut nodes = [None; 2];
    let mut counters = [None; 10];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    let report = output.capture(&allocator);
    assert_eq!(report.counters_written(), 10);
    assert_eq!(
        output
            .nodes()
            .first()
            .and_then(Option::as_ref)
            .map(|node| node.stats().counters_saturated()),
        Some(true)
    );
    for name in [
        "allocx-stats::resize_failures",
        "allocx-stats::in_place_resize_failures",
        "allocx-stats::trim_failures",
    ] {
        let counter = output
            .counters()
            .iter()
            .flatten()
            .find(|counter| counter.name() == name);
        assert!(
            counter.is_some_and(|counter| counter.value() == usize::MAX && counter.saturated())
        );
    }
}

#[cfg(feature = "inspect-ext")]
mod metric_defs {
    use allocx_core::diagnostic_metrics;

    diagnostic_metrics! {"allocx-stats";
        SNAPSHOT:"snapshot",Category,Code,Scalar,Current;
    }
}

#[cfg(feature = "inspect-ext")]
/// Status of the existing atomic-stats snapshot: code 1 for success,
/// otherwise an unavailable reading. Observing it does not retry the snapshot.
pub mod diag {
    pub use super::metric_defs::SNAPSHOT;
}
