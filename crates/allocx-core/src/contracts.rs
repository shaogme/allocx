mod error;

pub use error::{
    AllocError, AllocErrorKind, AllocRequestError, BackendDomain, BackendError, ErrorCause,
    ErrorFlags, ReserveError,
};

use crate::{AllocGoal, InvalidCeiling, LiveBlock, LiveSlot, replace_via_copy};
use core::{alloc::Layout, num::NonZeroUsize};

/// A validated, non-zero byte allocation request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AllocRequest {
    layout: Layout,
}

impl AllocRequest {
    /// Constructs a request from a valid layout, rejecting zero-sized layouts.
    pub fn try_new(layout: Layout) -> Result<Self, AllocRequestError> {
        if layout.size() == 0 {
            return Err(AllocRequestError::ZeroSize);
        }
        Ok(Self { layout })
    }

    /// Returns the exact layout represented by this request.
    pub const fn layout(&self) -> &Layout {
        &self.layout
    }
}

impl AllocRequest {
    /// Requests exactly this many bytes, with no implicit access to excess.
    pub const fn exact(self) -> AllocGoal {
        AllocGoal::exact(self)
    }

    /// Accepts optional excess up to `ceiling`, without changing the layout.
    pub const fn with_ceiling(self, ceiling: usize) -> Result<AllocGoal, InvalidCeiling> {
        AllocGoal::try_new(self, ceiling)
    }
}

/// Issues storage. This capability alone does not imply per-block retirement.
///
/// # Safety
/// Uphold C1–C4, C7, C10 and C11 over the *entire* issued prefix.
/// The returned base must have full provenance, be aligned to the unchanged
/// request, and provide exclusive writable storage in one live allocation.
/// The issued length is between the request size and ceiling, inclusive;
/// returning just the minimum is always permitted. Do not expose metadata,
/// live neighbours or a future reclaim region. Moving the handle, sharing it,
/// failure and unwind must preserve outstanding records. No new ownerless
/// allocations may remain on failure, no unwind after commitment.
/// See the [shared Core invariants](index.html#stable-invariant-identifiers).
pub unsafe trait Allocate {
    /// Allocates uninitialized storage; keep the record with its issuing domain.
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError>;

    /// Issues one block with every byte of its actual grant initialized to zero.
    /// The exact request, ceiling, domain, failure and commitment rules are
    /// the same as for ordinary allocation. This record never authorizes a
    /// write beyond the grant. Zero bits need not be a valid Rust value.
    #[inline]
    fn try_allocate_zeroed(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let block = self.try_allocate(goal)?;
        // SAFETY: The newly issued record exclusively authorizes this entire prefix.
        unsafe { block.pointer().as_ptr().write_bytes(0, block.granted_len()) };
        Ok(block)
    }

    /// Issues the same allocation record directly into reusable slot storage.
    ///
    /// The defaults adapt the by-value protocol. A direct implementation can
    /// stage request and length first and install the pointer on success.
    ///
    /// # Safety
    /// The destination is vacant, exclusively borrowed and never inspected
    /// while staged. An absent ceiling means exact; a present ceiling belongs
    /// to this request and lies in [request size, isize::MAX]. On success the
    /// same slot owns the one record. Refusal or precommit unwind must leave
    /// it vacant; no fallible work or unwind may follow publication.
    #[inline]
    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        ceiling: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        // SAFETY: The caller provides a validated request and ceiling.
        let goal = unsafe { AllocGoal::from_slot_args(request, ceiling) };
        *slot = LiveSlot::from_record(self.try_allocate(goal)?);
        Ok(())
    }
}

/// A byte range to preserve when an allocation is resized.
///
/// Offsets are relative to their respective allocation starts. A zero-length range is permitted
/// and copies no bytes.
pub struct ResizeRange {
    /// Byte offset in the old allocation.
    pub source_offset: usize,
    /// Byte offset in the new allocation.
    pub destination_offset: usize,
    /// Number of bytes to preserve.
    pub len: usize,
}

/// Authorizes retirement and replacement in the complete issuing domain.
///
/// # Safety
/// Uphold C1–C11, including accounting, routing and synchronization through
/// every shared alias. Resize must preserve all old bytes, metadata, routing
/// and committed charges on failure or precommit unwind. No unwind or
/// fallible work after commitment. Release cannot unwind or allocate.
/// See the [shared Core invariants](index.html#stable-invariant-identifiers).
pub unsafe trait Release: Allocate {
    /// Retires one generation using its exact request, not its granted length.
    /// Physical storage may be retained for reuse.
    ///
    /// # Safety
    /// Move the unique current record from this exact domain. No outstanding
    /// references, competing accesses or unretired values may remain.
    /// See the [shared Core invariants](index.html#stable-invariant-identifiers).
    unsafe fn release(&self, current: LiveBlock);

    /// Retires the record in this slot, leaving it vacant for reuse.
    ///
    /// Direct implementations need only clear the pointer and return the
    /// original request; the by-value adapter is the same release operation.
    ///
    /// # Safety
    /// The slot holds one unique current record for this exact domain, with
    /// no aliases, outstanding initialized values or competing access. No
    /// retirement work may allocate or unwind.
    #[inline]
    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        // SAFETY: The uniquely held slot is live and belongs to this domain.
        unsafe { self.release(slot.take().unwrap_unchecked()) }
    }

    /// Transfers the mapped representations as if all sources were read
    /// before any destination was written. Every success replaces the
    /// record and invalidates old views, even without an address change.
    ///
    /// # Safety
    /// The record must be uniquely held, live and from this domain with no
    /// references or concurrent accesses. Transfer complete, aligned values
    /// including padding; handle unmapped values separately. Source bytes
    /// may extend to the old granted length; destinations must fit the new
    /// minimum. Out-of-bound or overlapping mappings must be rejected before
    /// mutation. Obtain new views from the updated record.
    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        // SAFETY: Same ownership and value-transfer preconditions.
        unsafe { replace_via_copy(self, current, next, ranges) }
    }
}

/// # Safety
/// Uphold C1–C11 plus address and provenance stability on success.
/// See the [shared Core invariants](index.html#stable-invariant-identifiers).
pub unsafe trait InPlaceResize: Release {
    /// Renews this record at the same address, preserving the first
    /// `min(old.granted_len(), next.request().layout().size())` bytes
    /// including their initialization state. Failure changes nothing.
    ///
    /// # Safety
    /// As for [Release::try_resize], with no outstanding borrows, and every
    /// surviving value within the guaranteed prefix and properly aligned.
    /// See the [shared Core invariants](index.html#stable-invariant-identifiers).
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
    ) -> Result<(), AllocError>;
}

macro_rules! forward {
    ($receiver:ty) => {
        // SAFETY: Borrowing preserves the entire endpoint and its domain.
        unsafe impl<A: Allocate + ?Sized> Allocate for $receiver {
            #[inline]
            fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
                (**self).try_allocate(goal)
            }

            #[inline]
            fn try_allocate_zeroed(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
                (**self).try_allocate_zeroed(goal)
            }

            #[inline]
            unsafe fn try_allocate_into(
                &self,
                request: AllocRequest,
                ceiling: Option<NonZeroUsize>,
                slot: &mut LiveSlot,
            ) -> Result<(), AllocError> {
                // SAFETY: The caller provided the same unique vacant slot and goal.
                unsafe { (**self).try_allocate_into(request, ceiling, slot) }
            }
        }

        // SAFETY: Forward the complete transaction to its original issuer.
        unsafe impl<A: Release + ?Sized> Release for $receiver {
            #[inline]
            unsafe fn release(&self, current: LiveBlock) {
                // SAFETY: Same current record and domain.
                unsafe { (**self).release(current) }
            }

            #[inline]
            unsafe fn release_from(&self, slot: &mut LiveSlot) {
                // SAFETY: Same unique live slot and issuing domain.
                unsafe { (**self).release_from(slot) }
            }

            #[inline]
            unsafe fn try_resize(
                &self,
                current: &mut LiveBlock,
                next: AllocGoal,
                ranges: &[ResizeRange],
            ) -> Result<(), AllocError> {
                // SAFETY: Ownership and mappings transfer unchanged.
                unsafe { (**self).try_resize(current, next, ranges) }
            }
        }

        // SAFETY: Provided only when the issuer guarantees provenance stability.
        unsafe impl<A: InPlaceResize + ?Sized> InPlaceResize for $receiver {
            unsafe fn try_resize_in_place(
                &self,
                current: &mut LiveBlock,
                next: AllocGoal,
            ) -> Result<(), AllocError> {
                // SAFETY: Same current record and domain.
                unsafe { (**self).try_resize_in_place(current, next) }
            }
        }
    };
}

forward!(&A);
forward!(&mut A);

/// The amount of storage actually returned to the next memory source by a trim operation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TrimReport {
    bytes_released: usize,
    blocks_released: usize,
}

impl TrimReport {
    /// Creates a report with the exact completed byte and block counts.
    pub const fn new(bytes_released: usize, blocks_released: usize) -> Self {
        Self {
            bytes_released,
            blocks_released,
        }
    }

    /// Returns bytes returned to the next source, not necessarily to the operating system.
    pub const fn bytes_released(self) -> usize {
        self.bytes_released
    }

    /// Returns the number of completed release operations.
    pub const fn blocks_released(self) -> usize {
        self.blocks_released
    }
}

/// A trim failure together with work completed before the failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrimError {
    completed: TrimReport,
    cause: AllocError,
}

impl TrimError {
    /// Creates a partial-progress error without allocating diagnostic storage.
    pub const fn new(completed: TrimReport, cause: AllocError) -> Self {
        Self { completed, cause }
    }

    /// Returns work that completed before the failure.
    pub const fn completed(self) -> TrimReport {
        self.completed
    }

    /// Returns the reason trimming stopped.
    pub const fn cause(self) -> AllocError {
        self.cause
    }
}

/// # Safety
/// Implementations must uphold invariant C9 and preserve all live blocks while reclaiming storage.
/// See the [shared Core invariants](index.html#stable-invariant-identifiers).
pub unsafe trait Trim: Release {
    /// Reclaims storage containing no live allocation.
    ///
    /// A zero target performs no operation. The report measures bytes returned to the next source,
    /// not bytes returned to the operating system. Partial progress on failure is reported in
    /// `TrimError::completed`.
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError>;
}

// SAFETY: Exclusive access to the reference permits forwarding the exact maintenance request.
unsafe impl<A: Trim + ?Sized> Trim for &mut A {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        (**self).try_trim(target_bytes)
    }
}

/// Exact allocator statistics supplied to [`MemoryStats::from_parts`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MemoryStatsParts {
    /// Sum of live requested bytes, excluding backend rounding.
    pub live_requested_bytes: Option<usize>,
    /// Number of currently live allocations.
    pub live_blocks: Option<usize>,
    /// Bytes retained by the allocator, including reusable free blocks when measurable.
    pub retained_bytes: Option<usize>,
    /// Virtual address space reserved from the next source, when applicable.
    pub source_reserved_bytes: Option<usize>,
    /// Source bytes committed or resident, when applicable.
    pub source_committed_bytes: Option<usize>,
    /// Peak observed live requested bytes.
    pub peak_live_bytes: Option<usize>,
    /// Failed allocation requests, when counted.
    pub failed_requests: Option<usize>,
    /// Whether any reported counter saturated at `usize::MAX`.
    pub counters_saturated: bool,
}

/// An exact, non-allocating snapshot of allocator statistics.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MemoryStats {
    live_requested_bytes: Option<usize>,
    live_blocks: Option<usize>,
    retained_bytes: Option<usize>,
    source_reserved_bytes: Option<usize>,
    source_committed_bytes: Option<usize>,
    peak_live_bytes: Option<usize>,
    failed_requests: Option<usize>,
    counters_saturated: bool,
}

impl MemoryStats {
    /// Creates a snapshot from exact values; use `None` for unavailable measurements.
    pub const fn from_parts(parts: MemoryStatsParts) -> Self {
        Self {
            live_requested_bytes: parts.live_requested_bytes,
            live_blocks: parts.live_blocks,
            retained_bytes: parts.retained_bytes,
            source_reserved_bytes: parts.source_reserved_bytes,
            source_committed_bytes: parts.source_committed_bytes,
            peak_live_bytes: parts.peak_live_bytes,
            failed_requests: parts.failed_requests,
            counters_saturated: parts.counters_saturated,
        }
    }

    /// Returns the exact total requested size of live blocks, when available.
    pub const fn live_requested_bytes(self) -> Option<usize> {
        self.live_requested_bytes
    }

    /// Returns the exact count of live blocks, when available.
    pub const fn live_blocks(self) -> Option<usize> {
        self.live_blocks
    }

    /// Returns retained allocator storage, when measurable.
    pub const fn retained_bytes(self) -> Option<usize> {
        self.retained_bytes
    }

    /// Returns source-reserved virtual bytes, when applicable.
    pub const fn source_reserved_bytes(self) -> Option<usize> {
        self.source_reserved_bytes
    }

    /// Returns source-committed bytes, when applicable.
    pub const fn source_committed_bytes(self) -> Option<usize> {
        self.source_committed_bytes
    }

    /// Returns the peak exact live requested size, when available.
    pub const fn peak_live_bytes(self) -> Option<usize> {
        self.peak_live_bytes
    }

    /// Returns the number of failed requests, when counted.
    pub const fn failed_requests(self) -> Option<usize> {
        self.failed_requests
    }

    /// Returns whether any reported counter saturated.
    pub const fn counters_saturated(self) -> bool {
        self.counters_saturated
    }
}
