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
    live_blocks: usize,
}

#[derive(Clone, Copy)]
struct QuotaState {
    live: QuotaStats,
    reserved_bytes: usize,
    reserved_blocks: usize,
}

/// A wrapper that limits requests at its own allocation boundary.
pub struct Quota<A: Release> {
    inner: A,
    limits: QuotaLimits,
    state: Cell<QuotaState>,
}

struct QuotaReservation<'a> {
    state: &'a Cell<QuotaState>,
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
            state: Cell::new(QuotaState {
                live: QuotaStats {
                    live_requested_bytes: 0,
                    live_blocks: 0,
                },
                reserved_bytes: 0,
                reserved_blocks: 0,
            }),
        }
    }

    /// Returns committed live usage without including in-progress reservations.
    pub fn stats(&self) -> QuotaStats {
        self.state.get().live
    }

    /// Returns the immutable configured limits.
    pub const fn limits(&self) -> QuotaLimits {
        self.limits
    }

    fn reserve(&self, bytes: usize, blocks: usize) -> Result<QuotaReservation<'_>, AllocError> {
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
        if bytes > remaining_bytes || blocks > remaining_blocks {
            return Err(AllocError::quota_exceeded());
        }
        state.reserved_bytes += bytes;
        state.reserved_blocks += blocks;
        self.state.set(state);
        Ok(QuotaReservation {
            state: &self.state,
            bytes,
            blocks,
            committed: false,
        })
    }

    fn update_live_after_release(&self, request: AllocRequest) {
        let mut state = self.state.get();
        state.live.live_requested_bytes -= request.layout().size();
        state.live.live_blocks -= 1;
        self.state.set(state);
    }
}

impl QuotaReservation<'_> {
    fn commit_allocation(mut self) {
        let mut state = self.state.get();
        state.reserved_bytes -= self.bytes;
        state.reserved_blocks -= self.blocks;
        state.live.live_requested_bytes += self.bytes;
        state.live.live_blocks += self.blocks;
        self.state.set(state);
        self.committed = true;
    }

    fn commit_resize(mut self) {
        let mut state = self.state.get();
        state.reserved_bytes -= self.bytes;
        state.live.live_requested_bytes += self.bytes;
        self.state.set(state);
        self.committed = true;
    }
}

impl Drop for QuotaReservation<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let mut state = self.state.get();
            state.reserved_bytes -= self.bytes;
            state.reserved_blocks -= self.blocks;
            self.state.set(state);
        }
    }
}

// SAFETY: The reservation is committed only after inner allocation succeeds and is rolled back
// on an error or unwind; successful pointers retain the inner allocation-domain guarantees.
unsafe impl<A: Release> Allocate for Quota<A> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let reservation = self.reserve(request.layout().size(), 1)?;
        let pointer = self.inner.try_allocate(request)?;
        reservation.commit_allocation();
        Ok(pointer)
    }
}

// SAFETY: Each accepted block remains owned by the same inner domain and a valid release removes
// its exact request from committed usage only after inner release completes.
unsafe impl<A: Release> Release for Quota<A> {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller's pointer and request preconditions apply unchanged to the inner.
        unsafe { self.inner.release(pointer, request) };
        self.update_live_after_release(request);
    }

    unsafe fn try_resize(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        let old_bytes = old.layout().size();
        let new_bytes = new.layout().size();
        if new_bytes > old_bytes {
            let reservation = self.reserve(new_bytes - old_bytes, 0)?;
            // SAFETY: The caller's exact owner and complete range mapping are forwarded unchanged.
            let pointer = unsafe { self.inner.try_resize(pointer, old, new, ranges)? };
            reservation.commit_resize();
            return Ok(pointer);
        }
        // SAFETY: The caller's exact owner and complete range mapping are forwarded unchanged.
        let pointer = unsafe { self.inner.try_resize(pointer, old, new, ranges)? };
        let mut state = self.state.get();
        state.live.live_requested_bytes -= old_bytes - new_bytes;
        self.state.set(state);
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
        let new_bytes = new.layout().size();
        if new_bytes > old_bytes {
            let reservation = self.reserve(new_bytes - old_bytes, 0)?;
            // SAFETY: The caller's exact original request and unique owner are forwarded unchanged.
            unsafe { self.inner.try_resize_in_place(pointer, old, new)? };
            reservation.commit_resize();
            return Ok(());
        }
        // SAFETY: The caller's exact original request and unique owner are forwarded unchanged.
        unsafe { self.inner.try_resize_in_place(pointer, old, new)? };
        let mut state = self.state.get();
        state.live.live_requested_bytes -= old_bytes - new_bytes;
        self.state.set(state);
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
            live_blocks: 2,
        },
        reserved_bytes: 0,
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
