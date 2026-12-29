//! Deterministic layout routing and owner-tagged fallback allocation.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{
    alloc::Layout,
    cell::Cell,
    mem::{align_of, size_of},
    num::NonZeroUsize,
    ptr::{self, NonNull},
};

use allocx_core::{
    AllocError, AllocErrorKind, AllocGoal, AllocRequest, Allocate, ErrorFlags, InPlaceResize,
    Inspect, InspectNodeIndex, InspectOutput, LiveBlock, LiveSlot, MemoryStats, MemoryStatsParts,
    Release, ResizeRange, replace_via_copy,
};

/// Why a fixed layout route cannot be configured.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum LayoutBoundsError {
    /// The maximum size must be non-zero.
    ZeroSize,
    /// The maximum alignment must be a non-zero power of two.
    InvalidAlignment,
    /// The maximum size and alignment cannot form a valid layout.
    UnsupportedLayout,
}

/// A fixed size and alignment boundary for deterministic backend selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LayoutBounds {
    max_size: usize,
    max_align: usize,
}

/// The fixed set of primary allocation errors that may use the secondary backend.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FallbackPolicy {
    retry_exhausted: bool,
    retry_unsupported_layout: bool,
    retry_quota_exceeded: bool,
    retry_would_block: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct DiagnosticCounter {
    value: usize,
    saturated: bool,
}

impl DiagnosticCounter {
    const fn empty() -> Self {
        Self {
            value: 0,
            saturated: false,
        }
    }

    fn increment(&mut self) {
        let (value, overflowed) = self.value.overflowing_add(1);
        self.value = if overflowed { usize::MAX } else { value };
        self.saturated |= overflowed;
    }
}

/// A fixed-size snapshot of fallback retry and recovery counters.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FallbackStats {
    retry_exhausted: DiagnosticCounter,
    retry_unsupported_layout: DiagnosticCounter,
    retry_quota_exceeded: DiagnosticCounter,
    retry_would_block: DiagnosticCounter,
    secondary_recoveries: DiagnosticCounter,
    secondary_failures: DiagnosticCounter,
}

impl FallbackStats {
    const fn empty() -> Self {
        Self {
            retry_exhausted: DiagnosticCounter::empty(),
            retry_unsupported_layout: DiagnosticCounter::empty(),
            retry_quota_exceeded: DiagnosticCounter::empty(),
            retry_would_block: DiagnosticCounter::empty(),
            secondary_recoveries: DiagnosticCounter::empty(),
            secondary_failures: DiagnosticCounter::empty(),
        }
    }

    /// Returns the number of retries triggered by `Exhausted` errors.
    pub const fn retry_exhausted(self) -> usize {
        self.retry_exhausted.value
    }

    /// Returns whether the `Exhausted` retry counter saturated.
    pub const fn retry_exhausted_saturated(self) -> bool {
        self.retry_exhausted.saturated
    }

    /// Returns the number of retries triggered by `UnsupportedLayout` errors.
    pub const fn retry_unsupported_layout(self) -> usize {
        self.retry_unsupported_layout.value
    }

    /// Returns whether the `UnsupportedLayout` retry counter saturated.
    pub const fn retry_unsupported_layout_saturated(self) -> bool {
        self.retry_unsupported_layout.saturated
    }

    /// Returns the number of retries triggered by `QuotaExceeded` errors.
    pub const fn retry_quota_exceeded(self) -> usize {
        self.retry_quota_exceeded.value
    }

    /// Returns whether the `QuotaExceeded` retry counter saturated.
    pub const fn retry_quota_exceeded_saturated(self) -> bool {
        self.retry_quota_exceeded.saturated
    }

    /// Returns the number of retries triggered by `WouldBlock` errors.
    pub const fn retry_would_block(self) -> usize {
        self.retry_would_block.value
    }

    /// Returns whether the `WouldBlock` retry counter saturated.
    pub const fn retry_would_block_saturated(self) -> bool {
        self.retry_would_block.saturated
    }

    /// Returns the number of secondary allocations that recovered a primary failure.
    pub const fn secondary_recoveries(self) -> usize {
        self.secondary_recoveries.value
    }

    /// Returns whether the secondary recovery counter saturated.
    pub const fn secondary_recoveries_saturated(self) -> bool {
        self.secondary_recoveries.saturated
    }

    /// Returns the number of secondary allocations that also failed.
    pub const fn secondary_failures(self) -> usize {
        self.secondary_failures.value
    }

    /// Returns whether the secondary failure counter saturated.
    pub const fn secondary_failures_saturated(self) -> bool {
        self.secondary_failures.saturated
    }

    fn record_retry(&mut self, kind: AllocErrorKind) {
        match kind {
            AllocErrorKind::Exhausted => self.retry_exhausted.increment(),
            AllocErrorKind::UnsupportedLayout => self.retry_unsupported_layout.increment(),
            AllocErrorKind::QuotaExceeded => self.retry_quota_exceeded.increment(),
            AllocErrorKind::WouldBlock => self.retry_would_block.increment(),
            _ => {}
        }
    }

    fn counters_saturated(self) -> bool {
        self.retry_exhausted.saturated
            || self.retry_unsupported_layout.saturated
            || self.retry_quota_exceeded.saturated
            || self.retry_would_block.saturated
            || self.secondary_recoveries.saturated
            || self.secondary_failures.saturated
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OwnerHeader {
    backend: u8,
    payload_offset: usize,
}

/// A deterministic route between two explicit allocation backends.
pub struct ByLayout<A: Release, B: Release> {
    primary: A,
    bounds: LayoutBounds,
    secondary: B,
}

/// A fallback allocator that stores the selected owner immediately before each payload.
pub struct Fallback<A: Release, B: Release> {
    primary: A,
    secondary: B,
    policy: FallbackPolicy,
    stats: Cell<FallbackStats>,
}

impl LayoutBounds {
    /// Validates and creates a fixed layout split.
    pub fn try_new(max_size: usize, max_align: usize) -> Result<Self, LayoutBoundsError> {
        if max_size == 0 {
            return Err(LayoutBoundsError::ZeroSize);
        }
        if !max_align.is_power_of_two() {
            return Err(LayoutBoundsError::InvalidAlignment);
        }
        Layout::from_size_align(max_size, max_align)
            .map_err(|_| LayoutBoundsError::UnsupportedLayout)?;
        Ok(Self {
            max_size,
            max_align,
        })
    }

    /// Returns the largest request size routed to the primary backend.
    pub const fn max_size(self) -> usize {
        self.max_size
    }

    /// Returns the largest request alignment routed to the primary backend.
    pub const fn max_align(self) -> usize {
        self.max_align
    }
}

impl FallbackPolicy {
    /// Creates a retry policy for the secondary backend.
    pub const fn new(
        retry_exhausted: bool,
        retry_unsupported_layout: bool,
        retry_quota_exceeded: bool,
        retry_would_block: bool,
    ) -> Self {
        Self {
            retry_exhausted,
            retry_unsupported_layout,
            retry_quota_exceeded,
            retry_would_block,
        }
    }
}

impl Default for FallbackPolicy {
    fn default() -> Self {
        Self::new(true, true, false, false)
    }
}

impl<A: Release, B: Release> ByLayout<A, B> {
    /// Creates a route whose immutable bounds select the primary backend.
    ///
    /// # Safety
    /// Disjointness covers full accessible spans, including grants if enabled.
    /// While the route is in use, every pair of simultaneously live allocations returned by its
    /// primary and secondary backends must cover disjoint byte ranges. This includes the old and
    /// replacement blocks that coexist during a moving resize.
    pub const unsafe fn new(primary: A, bounds: LayoutBounds, secondary: B) -> Self {
        Self {
            primary,
            bounds,
            secondary,
        }
    }

    /// Returns the configured route bounds.
    pub const fn bounds(&self) -> LayoutBounds {
        self.bounds
    }

    fn selects_primary(&self, request: AllocRequest) -> bool {
        request.layout().size() <= self.bounds.max_size
            && request.layout().align() <= self.bounds.max_align
    }
}

impl<A: Release, B: Release> Fallback<A, B> {
    /// Creates a fallback route with an immutable retry policy.
    ///
    /// # Safety
    /// While the route is in use, every pair of simultaneously live backend allocations must
    /// cover disjoint byte ranges, including each backend's full block reserved for the owner
    /// header and payload. This includes the old and replacement blocks that coexist during a
    /// moving resize.
    pub const unsafe fn new(primary: A, secondary: B, policy: FallbackPolicy) -> Self {
        Self {
            primary,
            secondary,
            policy,
            stats: Cell::new(FallbackStats::empty()),
        }
    }

    /// Returns a fixed-size snapshot of route-local retry and recovery counters.
    pub fn diagnostics(&self) -> FallbackStats {
        self.stats.get()
    }

    fn backend_request(request: AllocRequest) -> Result<(AllocRequest, usize), AllocError> {
        let alignment = request.layout().align();
        let header_bytes = size_of::<OwnerHeader>();
        let payload_offset = header_bytes
            .checked_add(alignment - 1)
            .map(|value| value & !(alignment - 1))
            .ok_or(AllocError::unsupported_layout())?;
        let total_size = payload_offset
            .checked_add(request.layout().size())
            .ok_or(AllocError::unsupported_layout())?;
        let backend_align = alignment.max(align_of::<OwnerHeader>());
        let layout = Layout::from_size_align(total_size, backend_align)
            .map_err(|_| AllocError::unsupported_layout())?;
        let backend_request =
            AllocRequest::try_new(layout).map_err(|_| AllocError::unsupported_layout())?;
        Ok((backend_request, payload_offset))
    }

    fn should_retry(&self, error: AllocError) -> bool {
        let flags = error.flags();
        Self::allows(flags, ErrorFlags::exhausted(), self.policy.retry_exhausted)
            && Self::allows(
                flags,
                ErrorFlags::unsupported_layout(),
                self.policy.retry_unsupported_layout,
            )
            && Self::allows(
                flags,
                ErrorFlags::quota_exceeded(),
                self.policy.retry_quota_exceeded,
            )
            && Self::allows(
                flags,
                ErrorFlags::would_block(),
                self.policy.retry_would_block,
            )
            && !flags.contains(ErrorFlags::metadata_exhausted())
            && !flags.contains(ErrorFlags::corrupt_state())
            && !flags.contains(ErrorFlags::backend())
    }

    fn allows(flags: ErrorFlags, category: ErrorFlags, enabled: bool) -> bool {
        !flags.contains(category) || enabled
    }

    fn record_retry(&self, kind: AllocErrorKind) {
        let mut stats = self.stats.get();
        stats.record_retry(kind);
        self.stats.set(stats);
    }

    fn record_recovery(&self) {
        let mut stats = self.stats.get();
        stats.secondary_recoveries.increment();
        self.stats.set(stats);
    }

    fn record_secondary_failure(&self) {
        let mut stats = self.stats.get();
        stats.secondary_failures.increment();
        self.stats.set(stats);
    }

    fn owner_header(pointer: NonNull<u8>) -> OwnerHeader {
        let header_pointer = unsafe { pointer.as_ptr().sub(size_of::<OwnerHeader>()) };
        // SAFETY: Successful allocation places an initialized header in this reserved prefix.
        unsafe { ptr::read_unaligned(header_pointer.cast::<OwnerHeader>()) }
    }
}

// SAFETY: Each route's in-place capability is forwarded only when both candidates implement it;
// cross-route requests fail before touching the old allocation.
unsafe impl<A: InPlaceResize, B: InPlaceResize> InPlaceResize for ByLayout<A, B> {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
    ) -> Result<(), AllocError> {
        let old_primary = self.selects_primary(current.request());
        if old_primary != self.selects_primary(next.request()) {
            return Err(AllocError::unsupported_layout());
        }
        if old_primary {
            // SAFETY: The selected backend owns the old block and receives the exact requests.
            unsafe { self.primary.try_resize_in_place(current, next) }
        } else {
            // SAFETY: The selected backend owns the old block and receives the exact requests.
            unsafe { self.secondary.try_resize_in_place(current, next) }
        }
    }
}

impl<A: Inspect + Release, B: Inspect + Release> Inspect for ByLayout<A, B> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let Some(node) = output.push_node(
            "allocx-route::ByLayout",
            None,
            parent,
            MemoryStats::default(),
        ) else {
            return;
        };
        let Some(primary) = output.push_node(
            "allocx-route::primary",
            Some(0),
            Some(node),
            MemoryStats::default(),
        ) else {
            return;
        };
        self.primary.inspect(output, Some(primary));
        let Some(secondary) = output.push_node(
            "allocx-route::secondary",
            Some(1),
            Some(node),
            MemoryStats::default(),
        ) else {
            return;
        };
        self.secondary.inspect(output, Some(secondary));
    }
}

// SAFETY: Header arithmetic is validated before either backend is called. The header records the
// actual owner, and the returned payload is derived from that backend's live allocation.
unsafe impl<A: Release, B: Release> Allocate for Fallback<A, B> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        let (backend_request, payload_offset) = Self::backend_request(request)?;
        let (base, backend) = match self.primary.try_allocate(backend_request.exact()) {
            Ok(base) => (base, 0),
            Err(error) if self.should_retry(error) => {
                self.record_retry(error.kind());
                match self.secondary.try_allocate(backend_request.exact()) {
                    Ok(base) => {
                        self.record_recovery();
                        (base, 1)
                    }
                    Err(secondary_error) => {
                        self.record_secondary_failure();
                        return Err(secondary_error.with_prior(error));
                    }
                }
            }
            Err(error) => return Err(error),
        };
        let (base, _) = base
            .try_into_exact()
            .expect("exact upstream goal")
            .into_parts();
        // SAFETY: The immutable header and the exact outer request recover the
        // original address and layout; no inner token remains accessible.
        let payload = unsafe { base.offset(payload_offset as isize) };
        let header = OwnerHeader {
            backend,
            payload_offset,
        };
        // SAFETY: The reserved prefix immediately before payload is in the live backend block.
        unsafe {
            ptr::write_unaligned(
                payload
                    .pointer()
                    .as_ptr()
                    .sub(size_of::<OwnerHeader>())
                    .cast::<OwnerHeader>(),
                header,
            )
        };
        // SAFETY: The one payload fits the exact backend allocation.
        Ok(unsafe { payload.into_live(request) })
    }
}

// SAFETY: The live header identifies the backend and payload offset; release reconstructs the
// exact backend base and request without inferring ownership from an address range.
unsafe impl<A: Release, B: Release> Release for Fallback<A, B> {
    unsafe fn release(&self, current: LiveBlock) {
        let request = current.request();
        let pointer = current.pointer();
        let Ok((backend_request, expected_offset)) = Self::backend_request(request) else {
            return;
        };
        let header = Self::owner_header(pointer);
        if header.payload_offset != expected_offset {
            return;
        }
        let Ok(exact) = current.try_into_exact() else {
            return;
        };
        let (token, _) = exact.into_parts();
        // SAFETY: This is the inverse of the proved unique payload translation.
        let base = unsafe {
            token
                .offset(-(expected_offset as isize))
                .into_live(backend_request)
        };
        match header.backend {
            0 => {
                // SAFETY: Header tag 0 and the exact request identify the primary allocation.
                unsafe { self.primary.release(base) };
            }
            1 => {
                // SAFETY: Header tag 1 and the exact request identify the secondary allocation.
                unsafe { self.secondary.release(base) };
            }
            _ => {}
        }
    }
}

impl<A: Inspect + Release, B: Inspect + Release> Inspect for Fallback<A, B> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let diagnostics = self.diagnostics();
        let Some(node) = output.push_node(
            "allocx-route::Fallback",
            None,
            parent,
            MemoryStats::from_parts(MemoryStatsParts {
                counters_saturated: diagnostics.counters_saturated(),
                ..MemoryStatsParts::default()
            }),
        ) else {
            return;
        };
        output.push_counter(
            node,
            "allocx-route::retry_exhausted",
            diagnostics.retry_exhausted(),
            diagnostics.retry_exhausted_saturated(),
        );
        output.push_counter(
            node,
            "allocx-route::retry_unsupported_layout",
            diagnostics.retry_unsupported_layout(),
            diagnostics.retry_unsupported_layout_saturated(),
        );
        output.push_counter(
            node,
            "allocx-route::retry_quota_exceeded",
            diagnostics.retry_quota_exceeded(),
            diagnostics.retry_quota_exceeded_saturated(),
        );
        output.push_counter(
            node,
            "allocx-route::retry_would_block",
            diagnostics.retry_would_block(),
            diagnostics.retry_would_block_saturated(),
        );
        output.push_counter(
            node,
            "allocx-route::secondary_recoveries",
            diagnostics.secondary_recoveries(),
            diagnostics.secondary_recoveries_saturated(),
        );
        output.push_counter(
            node,
            "allocx-route::secondary_failures",
            diagnostics.secondary_failures(),
            diagnostics.secondary_failures_saturated(),
        );
        let Some(primary) = output.push_node(
            "allocx-route::primary",
            Some(0),
            Some(node),
            MemoryStats::default(),
        ) else {
            return;
        };
        self.primary.inspect(output, Some(primary));
        let Some(secondary) = output.push_node(
            "allocx-route::secondary",
            Some(1),
            Some(node),
            MemoryStats::default(),
        ) else {
            return;
        };
        self.secondary.inspect(output, Some(secondary));
    }
}

#[cfg(test)]
#[test]
fn route_counters_saturate_without_wrapping() {
    let mut stats = FallbackStats::empty();
    stats.retry_exhausted.value = usize::MAX;
    stats.record_retry(AllocErrorKind::Exhausted);
    stats.secondary_recoveries.increment();
    assert_eq!(stats.retry_exhausted(), usize::MAX);
    assert!(stats.retry_exhausted_saturated());
    assert_eq!(stats.secondary_recoveries(), 1);
    assert!(!stats.secondary_recoveries_saturated());
    assert!(stats.counters_saturated());
}

// SAFETY: The immutable predicate is a request rule, not an access budget.
// A cross-route move must hold both grants until copying has completed.
unsafe impl<A: Release, B: Release> Allocate for ByLayout<A, B> {
    #[inline(always)]
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        if self.selects_primary(goal.request()) {
            self.primary.try_allocate(goal)
        } else {
            self.secondary.try_allocate(goal)
        }
    }

    #[inline(always)]
    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        ceiling: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        // SAFETY: Same slot and authorized goal, with the same exact predicate.
        unsafe {
            if self.selects_primary(request) {
                self.primary.try_allocate_into(request, ceiling, slot)
            } else {
                self.secondary.try_allocate_into(request, ceiling, slot)
            }
        }
    }
}

// SAFETY: The original endpoint consumes the same unique record for
// every operation, independently of whether excess was issued.
unsafe impl<A: Release, B: Release> Release for ByLayout<A, B> {
    #[inline(always)]
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: R, not g, selects the exact issuing endpoint.
        unsafe {
            if self.selects_primary(current.request()) {
                self.primary.release(current)
            } else {
                self.secondary.release(current)
            }
        }
    }

    #[inline(always)]
    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        // SAFETY: Only the current exact layout selects the same issuer.
        unsafe {
            let request = slot.as_record().unwrap_unchecked().request();
            if self.selects_primary(request) {
                self.primary.release_from(slot)
            } else {
                self.secondary.release_from(slot)
            }
        }
    }

    #[inline(always)]
    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        let old = self.selects_primary(current.request());
        // SAFETY: Delegate the complete mapping only for the same endpoint,
        // or perform full replacement through the wrapper on a route change.
        unsafe {
            if old != self.selects_primary(goal.request()) {
                replace_via_copy(self, current, goal, ranges)
            } else if old {
                self.primary.try_resize(current, goal, ranges)
            } else {
                self.secondary.try_resize(current, goal, ranges)
            }
        }
    }
}
