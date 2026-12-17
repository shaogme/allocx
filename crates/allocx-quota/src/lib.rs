//! Request-byte and live-block budgets for an explicit allocator.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

mod book;
mod gate;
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

pub use book::{Book, Pending, Port};
pub use gate::{Gate, Local};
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
pub use {book::SharedBook, gate::Shared};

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
    QuotaAccessSnapshot, QuotaInitError, QuotaInitReason, QuotaLane, QuotaSnapshot, ShardedQuota,
    SnapshotError, Watermarks,
};

use core::{cell::Cell, num::NonZeroUsize};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, InPlaceResize, Inspect, InspectNodeIndex,
    InspectOutput, LiveBlock, LiveSlot, MemoryStats, MemoryStatsParts, Release, ResizeRange, Trim,
    TrimError, TrimReport, validate_resize_ranges,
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
struct AccessCharge {
    limit: usize,
    live: usize,
    reserved: usize,
}

#[derive(Clone, Copy)]
struct QuotaState<const E: usize> {
    requested: usize,
    blocks: usize,
    reserved_bytes: usize,
    reserved_blocks: usize,
    access: [AccessCharge; E],
}

/// A wrapper that limits requests at its own allocation boundary.
///
/// The default exact-only policy stores **no** access ledger. Use
/// [Quota::with_access_limit] for one independent access ledger (E=1).
/// The sealed constructors do not admit any other ledger count.
pub struct Quota<A: Release, const E: usize = 0> {
    inner: A,
    limits: QuotaLimits,
    state: Cell<QuotaState<E>>,
}

struct QuotaReservation<'a, const E: usize> {
    state: &'a Cell<QuotaState<E>>,
    goal: AllocGoal,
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
    /// Limits logical requests and live blocks. Never lends excess capacity.
    pub const fn new(inner: A, limits: QuotaLimits) -> Self {
        Self::from_ledgers(inner, limits, [])
    }

    /// Opts into excess subject to an independent accessible-byte limit
    /// across all records. Not a simultaneous-peak limit.
    pub const fn with_access_limit(inner: A, limits: QuotaLimits, max: usize) -> Quota<A, 1> {
        Quota::from_ledgers(
            inner,
            limits,
            [AccessCharge {
                limit: max,
                live: 0,
                reserved: 0,
            }],
        )
    }
}

impl<A: Release, const E: usize> Quota<A, E> {
    const fn from_ledgers(inner: A, limits: QuotaLimits, access: [AccessCharge; E]) -> Self {
        Self {
            inner,
            limits,
            state: Cell::new(QuotaState {
                requested: 0,
                blocks: 0,
                reserved_bytes: 0,
                reserved_blocks: 0,
                access,
            }),
        }
    }

    /// None means excess is disabled, even when supported downstream.
    pub const fn access_limit(&self) -> Option<usize> {
        match self.state.get().access.first() {
            Some(e) => Some(e.limit),
            None => None,
        }
    }

    /// Committed usage, excluding in-progress reservations. Without an E
    /// ledger every issue was exact, so access and request totals coincide.
    pub fn stats(&self) -> QuotaStats {
        let state = self.state.get();
        QuotaStats {
            live_requested_bytes: state.requested,
            live_blocks: state.blocks,
            live_accessible_bytes: state.access.first().map_or(state.requested, |e| e.live),
        }
    }

    /// Returns the immutable configured limits.
    pub const fn limits(&self) -> QuotaLimits {
        self.limits
    }

    #[inline(always)]
    fn reserve(
        &self,
        before: usize,
        previous_access: usize,
        goal: AllocGoal,
        blocks: usize,
    ) -> Result<QuotaReservation<'_, E>, AllocError> {
        let mut state = self.state.get();
        let used_bytes = state
            .requested
            .checked_add(state.reserved_bytes)
            .ok_or(AllocError::corrupt_state())?;
        let used_blocks = state
            .blocks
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
        let (goal, access) = if let Some(e) = state.access.first_mut() {
            let available = e
                .limit
                .checked_sub(e.live)
                .and_then(|n| n.checked_sub(e.reserved))
                .and_then(|n| n.checked_add(previous_access))
                .ok_or(AllocError::corrupt_state())?;
            let ceiling = goal.ceiling().min(available);
            let capped = goal
                .request()
                .with_ceiling(ceiling)
                .map_err(|_| AllocError::quota_exceeded())?;
            let hold = ceiling.saturating_sub(previous_access);
            e.reserved += hold;
            (capped, hold)
        } else {
            (goal.request().exact(), 0)
        };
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

    #[inline(always)]
    fn update_live_after_release(&self, request: AllocRequest, granted: usize) {
        let mut state = self.state.get();
        state.requested -= request.layout().size();
        state.blocks -= 1;
        if let Some(e) = state.access.first_mut() {
            e.live -= granted;
        }
        self.state.set(state);
    }
}

impl<const E: usize> QuotaReservation<'_, E> {
    #[inline(always)]
    fn commit(mut self, actual: usize) {
        // Re-read live state: nested calls may have committed unrelated
        // operations. All positive deltas were reserved before callbacks.
        let mut state = self.state.get();
        state.requested = state.requested - self.before + self.goal.request().layout().size();
        if let Some(e) = state.access.first_mut() {
            e.live = e.live - self.previous_access + actual;
        }
        state.blocks += self.blocks;
        self.unreserve(&mut state);
        self.state.set(state);
        self.committed = true;
    }

    #[inline(always)]
    fn unreserve(&self, state: &mut QuotaState<E>) {
        state.reserved_bytes -= self.bytes;
        state.reserved_blocks -= self.blocks;
        if let Some(e) = state.access.first_mut() {
            e.reserved -= self.access;
        }
    }
}

impl<const E: usize> Drop for QuotaReservation<'_, E> {
    fn drop(&mut self) {
        if !self.committed {
            let mut state = self.state.get();
            self.unreserve(&mut state);
            self.state.set(state);
        }
    }
}

// SAFETY: Quota accounting changes only after the inner in-place operation succeeds; the inner
// implementation preserves the original pointer and failure atomicity.
unsafe impl<A: InPlaceResize, const E: usize> InPlaceResize for Quota<A, E> {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
    ) -> Result<(), AllocError> {
        let reservation = self.reserve(
            current.request().layout().size(),
            current.granted_len(),
            next,
            0,
        )?;
        // SAFETY: Only the ceiling changes. Preserve the issuer and the live record.
        unsafe { self.inner.try_resize_in_place(current, reservation.goal)? };
        reservation.commit(current.granted_len());
        Ok(())
    }
}

// SAFETY: Q and E share the same transaction. Reservations precede all
// callbacks, cannot be borrowed by reentry and commit only actual usage.
unsafe impl<A: Release, const E: usize> Allocate for Quota<A, E> {
    #[inline(always)]
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let reservation = self.reserve(0, 0, goal, 1)?;
        // SAFETY: Transfer the entire grant without exposing the inner endpoint.
        let current = self.inner.try_allocate(reservation.goal)?;
        reservation.commit(current.granted_len());
        Ok(current)
    }

    #[inline(always)]
    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        ceiling: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        // SAFETY: Core supplies a valid pair. Reserve before calling the inner
        // endpoint so an error or precommit unwind cancels the pending charge.
        let goal = unsafe { AllocGoal::from_slot_args(request, ceiling) };
        let reservation = self.reserve(0, 0, goal, 1)?;
        let (request, ceiling) = reservation.goal.slot_args();
        // SAFETY: Only the valid upper bound is lowered; this slot is vacant.
        unsafe { self.inner.try_allocate_into(request, ceiling, slot)? };
        // SAFETY: Successful issuance published the sole record. The commit
        // below reads it and adjusts already-reserved accounting infallibly.
        reservation.commit(unsafe { slot.as_record().unwrap_unchecked() }.granted_len());
        Ok(())
    }
}

// SAFETY: The original endpoint consumes the same unique record for
// every operation, independently of whether excess was issued.
unsafe impl<A: Release, const E: usize> Release for Quota<A, E> {
    #[inline(always)]
    unsafe fn release(&self, current: LiveBlock) {
        let request = current.request();
        let granted = current.granted_len();
        // SAFETY: Same original record. Refund only after downstream release.
        unsafe { self.inner.release(current) };
        self.update_live_after_release(request, granted);
    }

    #[inline(always)]
    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        // SAFETY: The original record is live and belongs to this outer quota.
        let record = unsafe { slot.as_record().unwrap_unchecked() };
        let request = record.request();
        let granted = record.granted_len();
        // SAFETY: Release the same record before refunding that generation.
        unsafe { self.inner.release_from(slot) };
        self.update_live_after_release(request, granted);
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_resize_ranges(current, goal, ranges)?;
        let reservation = self.reserve(
            current.request().layout().size(),
            current.granted_len(),
            goal,
            0,
        )?;
        // SAFETY: Only the optional ceiling is shortened; every destination
        // must already fit the requested minimum.
        unsafe { self.inner.try_resize(current, reservation.goal, ranges)? };
        reservation.commit(current.granted_len());
        Ok(())
    }
}

// SAFETY: Trim only forwards the maintenance request; quota tracks client live blocks, which trim
// does not change.
unsafe impl<A: Trim, const E: usize> Trim for Quota<A, E> {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        self.inner.try_trim(target_bytes)
    }
}

impl<A: Inspect + Release, const E: usize> Inspect for Quota<A, E> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let usage = self.stats();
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
    #[inline(always)]
    fn try_allocate(&self, _request: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.allocations.set(self.allocations.get() + 1);
        Err(AllocError::exhausted())
    }
}

#[cfg(test)]
unsafe impl Release for CountingAllocator {
    #[inline(always)]
    unsafe fn release(&self, _current: LiveBlock) {}
}

#[cfg(test)]
#[test]
fn usage_near_usize_max_rejects_overflowing_request_before_inner_call() {
    let inner = CountingAllocator {
        allocations: Cell::new(0),
    };
    let quota = Quota::new(inner, QuotaLimits::new(usize::MAX, usize::MAX));
    quota.state.set(QuotaState {
        requested: usize::MAX - 2,
        blocks: 2,
        access: [],
        reserved_bytes: 0,
        reserved_blocks: 0,
    });
    let request = AllocRequest::try_new(
        Layout::from_size_align(3, 1).unwrap_or_else(|_| panic!("valid test layout")),
    )
    .unwrap_or_else(|_| panic!("nonzero test request"));

    assert_eq!(
        quota
            .try_allocate(request.exact())
            .expect_err("operation must reject this request"),
        AllocError::quota_exceeded()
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
