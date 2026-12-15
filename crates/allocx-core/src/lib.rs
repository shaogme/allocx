#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![doc = include_str!("../../../docs/safety/core-allocation-contracts.md")]

#[cfg(feature = "inspect-ext")]
pub mod diagnostics;

#[cfg(feature = "diagnostic-events")]
/// Exact monotonic event counter with a sticky overflow indicator.
#[derive(Clone, Copy, Debug, Default)]
pub struct EventCount {
    /// Value clamped at the maximum representable count.
    pub value: usize,
    /// True only once the exact count has exceeded `usize::MAX`.
    pub overflow: bool,
}
#[cfg(feature = "diagnostic-events")]
impl EventCount {
    /// A zero count with no arithmetic overflow.
    pub const ZERO: Self = Self {
        value: 0,
        overflow: false,
    };
    /// Adds an increment, saturating the count and retaining any overflow.
    pub fn add(&mut self, amount: usize) {
        if let Some(sum) = self.value.checked_add(amount) {
            self.value = sum;
        } else {
            self.value = usize::MAX;
            self.overflow = true;
        }
    }
}

mod budget;
mod capabilities;
mod contracts;
mod domain;
mod ownership;
mod recovery;

pub use budget::{
    BudgetAxis, BudgetCharge, BudgetCut, BudgetError, BudgetHold, BudgetKind, BudgetPort, Endpoint,
    Lease, Metadata, Page, Rebuild, Transaction, Unmetered, Vm,
};

pub use capabilities::{
    AllocatorAware, InspectableRelease, NewIn, TryClone, TryCloneIn, TryDowngrade, TryExtend,
    TryFromBorrowedIn, TryFromIterIn, TryInsertAt, TryNewIn, TryPush, TryPushBack, TryPushFront,
    TryReserve, TryUpgrade, TryWithCapacityIn, ViaClone,
};

pub use contracts::{
    AllocError, AllocErrorKind, AllocRequest, AllocRequestError, Allocate, BackendDomain,
    BackendError, ErrorCause, ErrorFlags, InPlaceResize, Inspect, InspectCounter,
    InspectCounterSpec, InspectNode, InspectNodeIndex, InspectOutput, InspectOutputError,
    InspectReport, MemoryStats, MemoryStatsParts, Release, ReserveError, ResizeRange, Trim,
    TrimError, TrimReport, Zeroed,
};

pub use domain::{Domain, DomainMember, DomainRef, SameDomain};

pub use ownership::{BlockGuard, InitGuard, RawBuffer};

pub use recovery::{
    BuildError, BuildInError, BuildParts, CloneBuildError, CollectError, CollectParts, InsertError,
    InsertErrorKind, PushError, RecoverBuild, RefCountError,
};

/// Checks whether two handles borrow the same complete [`Domain`].
///
/// A positive answer proves that either endpoint can release or resize a
/// block from the other, subject to the remaining [`Release`] preconditions
/// (exact current request, liveness, unique ownership and no aliasing).
/// A resize may still fail. `None` means unproven, not necessarily incompatible.
/// The check is constant-time and never queries the underlying allocator.
pub fn prove_same_domain<'a, D: DomainMember + ?Sized, S: DomainMember + ?Sized>(
    destination: &'a D,
    source: &'a S,
) -> Option<SameDomain<'a, D, S>> {
    SameDomain::check(destination, source)
}

/// Checks the arithmetic and disjointness requirements of a resize mapping (C8).
///
/// An offset may equal its request size only for an empty range. Nonempty
/// sources are pairwise disjoint, as are destinations; a destination may
/// overlap a source. This takes O(r²) time and no allocation. It does **not**
/// prove ownership, initialization, alignment or complete value transfer.
///
/// # Errors
/// Returns [`AllocError::corrupt_state`] on overflow, out-of-bounds offsets
/// or overlapping sources or destinations.
#[inline]
pub fn validate_resize_ranges(
    old: AllocRequest,
    new: AllocRequest,
    ranges: &[ResizeRange],
) -> Result<(), AllocError> {
    for (index, range) in ranges.iter().enumerate() {
        let Some(source_end) = range.source_offset.checked_add(range.len) else {
            return Err(AllocError::corrupt_state());
        };
        let Some(destination_end) = range.destination_offset.checked_add(range.len) else {
            return Err(AllocError::corrupt_state());
        };
        if source_end > old.layout().size() || destination_end > new.layout().size() {
            return Err(AllocError::corrupt_state());
        }
        if range.len == 0 {
            continue;
        }
        for other in ranges.iter().take(index) {
            if other.len == 0 {
                continue;
            }
            let Some(other_source_end) = other.source_offset.checked_add(other.len) else {
                return Err(AllocError::corrupt_state());
            };
            let Some(other_destination_end) = other.destination_offset.checked_add(other.len)
            else {
                return Err(AllocError::corrupt_state());
            };
            let sources_overlap =
                range.source_offset < other_source_end && other.source_offset < source_end;
            let destinations_overlap = range.destination_offset < other_destination_end
                && other.destination_offset < destination_end;
            if sources_overlap || destinations_overlap {
                return Err(AllocError::corrupt_state());
            }
        }
    }
    Ok(())
}
