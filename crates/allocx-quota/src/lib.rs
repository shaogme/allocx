//! Request-byte and live-block budgets for an explicit allocator.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

mod book;
mod ledger;
mod metrics;
mod overlap;

#[cfg(all(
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
mod sharded;

pub use book::{Book, Gate, Local, Pending, Port};
pub use metrics::{AxisSnapshot, BudgetLimits, BudgetSnapshot, OwnerBalance, OwnerSnapshot};
pub use overlap::{AdmissionError, NoStageResize, Overlap};

#[cfg(all(
    feature = "shared-book",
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
pub use book::{Shared, SharedBook};

#[cfg(all(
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
pub use sharded::{
    QuotaInitError, QuotaInitReason, QuotaLane, QuotaSnapshot, ShardedQuota, SnapshotError,
    Watermarks,
};

use core::{cell::Cell, ptr::NonNull};

use allocx_core::{
    AllocError, AllocRequest, Allocate, InPlaceResize, Inspect, InspectNodeIndex, InspectOutput,
    MemoryStats, MemoryStatsParts, Release, ResizeRange, Trim, TrimError, TrimReport,
    grant::{GrantEndpoint, GrantGoal, RawGrant},
    validate_grant_ranges,
};

#[cfg(test)]
use core::alloc::Layout;

/// Immutable limits for client-requested bytes and live blocks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuotaLimits {
    max_live_bytes: usize,
    max_live_blocks: usize,
}

/// Logical request limits. Unified resize charges only positive net growth.
pub type RequestedBudget = QuotaLimits;

/// A coherent snapshot of a quota's committed live usage.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct QuotaStats {
    live_requested_bytes: usize,
    live_accessible_bytes: usize,
    live_blocks: usize,
}

#[derive(Clone, Copy)]
struct QuotaState {
    live: QuotaStats,
    reserved_bytes: usize,
    reserved_access: usize,
    reserved_blocks: usize,
}

/// A wrapper that limits requests at its own allocation boundary.
pub struct Quota<A: Release> {
    inner: A,
    limits: QuotaLimits,
    access_limit: Option<usize>,
    state: Cell<QuotaState>,
}

struct QuotaReservation<'a> {
    state: &'a Cell<QuotaState>,
    goal: GrantGoal,
    before: usize,
    previous_access: usize,
    access: usize,
    bytes: usize,
    blocks: usize,
    committed: bool,
}

impl QuotaLimits {
    /// Creates byte and block limits.
    pub const fn new(max_live_bytes: usize, max_live_blocks: usize) -> Self {
        Self {
            max_live_bytes,
            max_live_blocks,
        }
    }

    /// Returns the maximum committed client-requested bytes.
    pub const fn max_live_bytes(self) -> usize {
        self.max_live_bytes
    }

    /// Returns the maximum committed live blocks.
    pub const fn max_live_blocks(self) -> usize {
        self.max_live_blocks
    }
}

impl QuotaStats {
    /// All accessible bytes, including ordinary requests, not backend retention.
    pub const fn live_accessible_bytes(self) -> usize {
        self.live_accessible_bytes
    }

    /// Returns the committed client-requested bytes.
    pub const fn live_requested_bytes(self) -> usize {
        self.live_requested_bytes
    }

    /// Returns the committed live block count.
    pub const fn live_blocks(self) -> usize {
        self.live_blocks
    }
}

impl<A: Release> Quota<A> {
    /// Wraps an allocator with request-byte and live-block limits.
    pub const fn new(inner: A, limits: QuotaLimits) -> Self {
        Self {
            inner,
            limits,
            access_limit: None,
            state: Cell::new(QuotaState {
                live: QuotaStats {
                    live_requested_bytes: 0,
                    live_accessible_bytes: 0,
                    live_blocks: 0,
                },
                reserved_bytes: 0,
                reserved_access: 0,
                reserved_blocks: 0,
            }),
        }
    }

    /// Opts into excess grants subject to a second, independent limit on
    /// accessible bytes across both protocols. Not a simultaneous-peak limit.
    pub const fn with_access_limit(inner: A, limits: QuotaLimits, max: usize) -> Self
    where
        A: GrantEndpoint,
    {
        let mut result = Self::new(inner, limits);
        result.access_limit = Some(max);
        result
    }

    /// None means excess grants are disabled, even when supported downstream.
    pub const fn access_limit(&self) -> Option<usize> {
        self.access_limit
    }

    /// Returns committed live usage without including in-progress reservations.
    pub fn stats(&self) -> QuotaStats {
        self.state.get().live
    }

    /// Returns the immutable configured limits.
    pub const fn limits(&self) -> QuotaLimits {
        self.limits
    }

    fn reserve(
        &self,
        before: usize,
        previous_access: usize,
        goal: GrantGoal,
        blocks: usize,
    ) -> Result<QuotaReservation<'_>, AllocError> {
        let mut state = self.state.get();
        let used_bytes = state
            .live
            .live_requested_bytes
            .checked_add(state.reserved_bytes)
            .ok_or(AllocError::corrupt_state())?;
        let used_blocks = state
            .live
            .live_blocks
            .checked_add(state.reserved_blocks)
            .ok_or(AllocError::corrupt_state())?;
        if used_bytes > self.limits.max_live_bytes || used_blocks > self.limits.max_live_blocks {
            return Err(AllocError::corrupt_state());
        }
        let remaining_bytes = self.limits.max_live_bytes - used_bytes;
        let remaining_blocks = self.limits.max_live_blocks - used_blocks;
        let requested = goal.request().layout().size();
        let bytes = requested.saturating_sub(before);
        if bytes > remaining_bytes || blocks > remaining_blocks {
            return Err(AllocError::quota_exceeded());
        }
        let ceiling = match self.access_limit {
            None => requested,
            Some(limit) => {
                let available = limit
                    .checked_sub(state.live.live_accessible_bytes)
                    .and_then(|n| n.checked_sub(state.reserved_access))
                    .and_then(|n| n.checked_add(previous_access))
                    .ok_or(AllocError::corrupt_state())?;
                goal.ceiling().min(available)
            }
        };
        let goal = GrantGoal::try_new(goal.request(), ceiling)
            .map_err(|_| AllocError::quota_exceeded())?;
        let access = ceiling.saturating_sub(previous_access);
        state.reserved_access += access;
        state.reserved_bytes += bytes;
        state.reserved_blocks += blocks;
        self.state.set(state);
        Ok(QuotaReservation {
            state: &self.state,
            goal,
            before,
            previous_access,
            access,
            bytes,
            blocks,
            committed: false,
        })
    }

    fn update_live_after_release(&self, request: AllocRequest, granted: usize) {
        let mut state = self.state.get();
        state.live.live_requested_bytes -= request.layout().size();
        state.live.live_blocks -= 1;
        state.live.live_accessible_bytes -= granted;
        self.state.set(state);
    }
}

impl QuotaReservation<'_> {
    fn commit(mut self, actual: usize) {
        // Re-read live state: nested calls may have committed unrelated
        // operations. All positive deltas were reserved before callbacks.
        let mut state = self.state.get();
        state.live.live_requested_bytes =
            state.live.live_requested_bytes - self.before + self.goal.request().layout().size();
        state.live.live_accessible_bytes =
            state.live.live_accessible_bytes - self.previous_access + actual;
        state.live.live_blocks += self.blocks;
        self.unreserve(&mut state);
        self.state.set(state);
        self.committed = true;
    }

    fn unreserve(&self, state: &mut QuotaState) {
        state.reserved_bytes -= self.bytes;
        state.reserved_blocks -= self.blocks;
        state.reserved_access -= self.access;
    }
}

impl Drop for QuotaReservation<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let mut state = self.state.get();
            self.unreserve(&mut state);
            self.state.set(state);
        }
    }
}

// SAFETY: The reservation is committed only after inner allocation succeeds and is rolled back
// on an error or unwind; successful pointers retain the inner allocation-domain guarantees.
unsafe impl<A: Release> Allocate for Quota<A> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let reservation = self.reserve(0, 0, GrantGoal::exact(request), 1)?;
        let pointer = self.inner.try_allocate(request)?;
        reservation.commit(request.layout().size());
        Ok(pointer)
    }
}

// SAFETY: Each accepted block remains owned by the same inner domain and a valid release removes
// its exact request from committed usage only after inner release completes.
unsafe impl<A: Release> Release for Quota<A> {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller's pointer and request preconditions apply unchanged to the inner.
        unsafe { self.inner.release(pointer, request) };
        self.update_live_after_release(request, request.layout().size());
    }

    unsafe fn try_resize(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        let old_bytes = old.layout().size();
        let reservation = self.reserve(old_bytes, old_bytes, GrantGoal::exact(new), 0)?;
        // SAFETY: Unchanged ordinary owner and value transfer obligations.
        let pointer = unsafe { self.inner.try_resize(pointer, old, new, ranges)? };
        reservation.commit(new.layout().size());
        Ok(pointer)
    }
}

// SAFETY: Quota accounting changes only after the inner in-place operation succeeds; the inner
// implementation preserves the original pointer and failure atomicity.
unsafe impl<A: InPlaceResize> InPlaceResize for Quota<A> {
    unsafe fn try_resize_in_place(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<(), AllocError> {
        let old_bytes = old.layout().size();
        let reservation = self.reserve(old_bytes, old_bytes, GrantGoal::exact(new), 0)?;
        // SAFETY: Unchanged ordinary owner and value transfer obligations.
        unsafe { self.inner.try_resize_in_place(pointer, old, new)? };
        reservation.commit(new.layout().size());
        Ok(())
    }
}

// SAFETY: Q and E share the same transaction. Reservations precede all
// callbacks, cannot be borrowed by reentry and commit only actual usage.
unsafe impl<A: GrantEndpoint> GrantEndpoint for Quota<A> {
    unsafe fn try_allocate_grant(&self, goal: GrantGoal) -> Result<RawGrant, AllocError> {
        let reservation = self.reserve(0, 0, goal, 1)?;
        // SAFETY: Transfer the entire grant without exposing the inner endpoint.
        let current = unsafe { self.inner.try_allocate_grant(reservation.goal)? };
        reservation.commit(current.granted_len());
        Ok(current)
    }

    unsafe fn release_grant(&self, current: RawGrant) {
        let request = current.request();
        let granted = current.granted_len();
        // SAFETY: Same original record. Refund only after downstream release.
        unsafe { self.inner.release_grant(current) };
        self.update_live_after_release(request, granted);
    }

    unsafe fn try_resize_grant(
        &self,
        current: &mut RawGrant,
        goal: GrantGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_grant_ranges(current, goal, ranges)?;
        let reservation = self.reserve(
            current.request().layout().size(),
            current.granted_len(),
            goal,
            0,
        )?;
        // SAFETY: Only the optional ceiling is shortened; every destination
        // must already fit the requested minimum.
        unsafe {
            self.inner
                .try_resize_grant(current, reservation.goal, ranges)?
        };
        reservation.commit(current.granted_len());
        Ok(())
    }
}

// SAFETY: Trim only forwards the maintenance request; quota tracks client live blocks, which trim
// does not change.
unsafe impl<A: Trim> Trim for Quota<A> {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        self.inner.try_trim(target_bytes)
    }
}

impl<A: Inspect + Release> Inspect for Quota<A> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let usage = self.state.get().live;
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_requested_bytes: Some(usage.live_requested_bytes),
            live_blocks: Some(usage.live_blocks),
            ..MemoryStatsParts::default()
        });
        let Some(node) = output.push_node("allocx-quota::Quota", None, parent, stats) else {
            return;
        };
        output.push_counter(
            node,
            "allocx-quota::max_live_bytes",
            self.limits.max_live_bytes,
            false,
        );
        output.push_counter(
            node,
            "allocx-quota::max_live_blocks",
            self.limits.max_live_blocks,
            false,
        );
        self.inner.inspect(output, Some(node));
    }
}

#[cfg(test)]
struct CountingAllocator {
    allocations: Cell<usize>,
}

#[cfg(test)]
unsafe impl Allocate for CountingAllocator {
    fn try_allocate(&self, _request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.allocations.set(self.allocations.get() + 1);
        Err(AllocError::exhausted())
    }
}

#[cfg(test)]
unsafe impl Release for CountingAllocator {
    unsafe fn release(&self, _pointer: NonNull<u8>, _request: AllocRequest) {}
}

#[cfg(test)]
#[test]
fn usage_near_usize_max_rejects_overflowing_request_before_inner_call() {
    let inner = CountingAllocator {
        allocations: Cell::new(0),
    };
    let quota = Quota::new(inner, QuotaLimits::new(usize::MAX, usize::MAX));
    quota.state.set(QuotaState {
        live: QuotaStats {
            live_requested_bytes: usize::MAX - 2,
            live_accessible_bytes: usize::MAX - 2,
            live_blocks: 2,
        },
        reserved_bytes: 0,
        reserved_access: 0,
        reserved_blocks: 0,
    });
    let request = AllocRequest::try_new(
        Layout::from_size_align(3, 1).unwrap_or_else(|_| panic!("valid test layout")),
    )
    .unwrap_or_else(|_| panic!("nonzero test request"));

    assert_eq!(
        quota.try_allocate(request),
        Err(AllocError::quota_exceeded())
    );
    assert_eq!(quota.inner.allocations.get(), 0);
    assert_eq!(quota.stats().live_requested_bytes(), usize::MAX - 2);
    assert_eq!(quota.stats().live_blocks(), 2);
}

#[cfg(feature = "inspect-ext")]
mod metric_defs {
    use allocx_core::diagnostic_metrics;

    diagnostic_metrics! {"allocx-quota";
        SNAPSHOT:"snapshot",Category,Code,Scalar,Current;
    }
}

#[cfg(feature = "inspect-ext")]
/// Status of the existing coherent quota snapshot: code 1 for success,
/// otherwise an unavailable reading describing the snapshot error.
pub mod diag {
    pub use super::metric_defs::SNAPSHOT;
}
