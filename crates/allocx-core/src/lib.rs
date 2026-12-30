#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![doc = include_str!("invariants.md")]

mod budget;
mod capabilities;
mod contracts;
mod domain;
mod inspect;
mod live;
#[cfg(feature = "inspect-ext")]
mod metrics;
mod ownership;
mod prefix;
mod recovery;
#[cfg(feature = "panic-report")]
mod report;
mod reserve;
mod value;

pub use budget::{
    BudgetAxis, BudgetCharge, BudgetCut, BudgetError, BudgetKind, BudgetPort, Endpoint, HoldDriver,
    Lease, Metadata, Page, Rebuild, Reservation, Settlement, SettlementOutcome, Terminal,
    Transaction, Unmetered, Vm,
};

pub use capabilities::{
    AllocatorAware, InspectableRelease, NewIn, TryClone, TryCloneIn, TryDefault, TryDefaultIn,
    TryDowngrade, TryExtend, TryFromBorrowedIn, TryFromIterIn, TryInsertAt, TryMapIn, TryNewIn,
    TryPush, TryPushBack, TryPushFront, TryReserve, TryUpgrade, TryWithCapacityIn, ViaClone,
};

pub use contracts::{
    AllocError, AllocErrorKind, AllocRequest, AllocRequestError, Allocate, BackendDomain,
    BackendError, ErrorCause, ErrorFlags, InPlaceResize, MemoryStats, MemoryStatsParts, Release,
    ReserveError, ResizeRange, Trim, TrimError, TrimReport,
};

pub use reserve::ExactOnly;

pub use domain::{Domain, DomainMember, DomainRef, SameDomain, TaggedDomainRef};

pub use inspect::{
    Inspect, InspectCounter, InspectCounterSpec, InspectNode, InspectNodeIndex, InspectOutput,
    InspectOutputError, InspectReport,
};

pub use ownership::{BlockGuard, RawBuffer};

pub use recovery::{
    BuildError, BuildInError, BuildParts, CollectError, CollectParts, InsertError, InsertErrorKind,
    MapBuildError, PushError, RecoverBuild, RefCountError,
};

pub use live::{
    AllocGoal, ExactBase, ExactStorage, InvalidCeiling, LiveBlock, LiveSlot, OwnedBlock,
    SlotPublication,
};

use core::{
    mem::{MaybeUninit, replace},
    ptr::copy_nonoverlapping,
};

/// Bounded failure diagnostics for adapters that choose to panic.
///
/// A report owns only copied facts and a static operation label. Formatting writes
/// directly to the supplied sink without allocating or formatting a recovered
/// input. This is not a guarantee about user projections, destructors, sinks,
/// panic hooks, the panic runtime, or how the host displays messages. Use the
/// fallible operation, not the diagnostic text, for recovery or program logic.
#[cfg(feature = "panic-report")]
pub mod panic_report {
    pub use crate::report::{DescribePanic, PanicCause, PanicReport, Role, Site, Unit};
}

/// Owners of a contiguous initialized prefix and its detached ranges.
pub mod typed {
    pub use crate::{
        prefix::{Prefix, Remainder, Tail},
        reserve::{GrantPolicy, Growth, ReservePolicy},
        value::OwnedValue,
    };
}

/// Optional diagnostics sidecar. Coordinates are local to this capture;
/// measurements are never ownership evidence or budget authority.
///
/// The same traversal populates all three buffers. Structural work must
/// fit the remaining budget **before** touching a variable-size directory.
/// A single unavailable reading replaces the family if scanning is denied.
///
/// ```
/// use allocx_core::{Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
///     diagnostic_metrics, diagnostics::{Cost, Coverage, DiagnosticRequest, Reading, Window}};
/// diagnostic_metrics! { "example";
///     HIST: "occupancy", Bucket, Pages, Bin, Current;
/// }
/// struct Pages;
/// impl Inspect for Pages {
///     fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
///         let Some(node) = out.push_node("example::Pages", None, parent, MemoryStats::default()) else { return; };
///         if let Some(w) = out.prepare(node, &HIST, 2, Cost::Scan(3)) {
///             // Here the caller's directory has three pages: one empty and two full.
///             w.counts(0, &[1, 2], Window::Node, Coverage::Whole);
///         }
///     }
/// }
/// let mut nodes = [None];
/// let mut detail = [None; 2];
/// let selection = [HIST];
/// let mut out = InspectOutput::with_diagnostics(&mut nodes, &mut [], &mut detail,
///     DiagnosticRequest::selected(&selection).with_scan_budget(3)).unwrap();
/// assert_eq!(out.capture(&Pages).nodes_written(), 1);
/// assert_eq!(out.diagnostics()[1].unwrap().value, Reading::Exact(2));
/// assert_eq!(out.diagnostic_report().unwrap().scan_used, 3);
/// ```
#[cfg(feature = "inspect-ext")]
pub mod diagnostics {
    pub use crate::{
        inspect::{Batch, Cost, DiagnosticError, DiagnosticRequest, FastOnly},
        metrics::{
            Axis, Coverage, Diagnostic, DiagnosticReport, Kind, MetricDef, MetricShape, Period,
            Reading, Reason, Unit, Window,
        },
    };

    #[cfg(target_has_atomic = "ptr")]
    pub use crate::metrics::AtomicEvent;
}

/// A monotonic event count or maximum, with a sticky overflow indicator.
#[cfg(feature = "diagnostic-events")]
#[derive(Clone, Copy, Debug, Default)]
pub struct EventCount {
    value: usize,
    overflow: bool,
}

#[cfg(feature = "diagnostic-events")]
impl EventCount {
    /// A zero count with no arithmetic overflow.
    pub const fn zero() -> Self {
        Self {
            value: 0,
            overflow: false,
        }
    }

    /// Adds an increment, saturating the count and retaining any overflow.
    pub fn add(&mut self, amount: usize) {
        if let Some(sum) = self.value.checked_add(amount) {
            self.value = sum;
        } else {
            self.value = usize::MAX;
            self.overflow = true;
        }
    }

    /// Returns the count or maximum, clamped to the representable range.
    pub const fn value(self) -> usize {
        self.value
    }

    /// Distinguishes arithmetic overflow from exactly reaching the maximum.
    pub const fn overflowed(self) -> bool {
        self.overflow
    }

    /// Observes a candidate maximum. None means the candidate calculation
    /// exceeded the representable range and must leave overflow set.
    pub fn observe_peak(&mut self, value: Option<usize>) {
        self.value = self.value.max(value.unwrap_or(usize::MAX));
        self.overflow |= value.is_none();
    }
}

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

/// Performs a simultaneous replacement through this endpoint, not its resize override.
///
/// # Safety
/// Only an endpoint implementing its own resize policy may select this path;
/// never bypass an outer budget or other policy. The caller must meet all
/// ownership and typed obligations of [Release::try_resize].
#[inline]
pub unsafe fn replace_via_copy<A: Release + ?Sized>(
    endpoint: &A,
    current: &mut LiveBlock,
    next: AllocGoal,
    ranges: &[ResizeRange],
) -> Result<(), AllocError> {
    validate_resize_ranges(current, next, ranges)?;
    // No fallible work or user callbacks after issuance. The local variable
    // owns the disjoint candidate until commitment.
    let replacement = endpoint.try_allocate(next)?;
    for range in ranges {
        if range.len != 0 {
            // SAFETY: Checked endpoints in disjoint allocations; use opaque
            // bytes to preserve padding and uninitialized storage.
            unsafe {
                copy_nonoverlapping(
                    current
                        .pointer()
                        .cast::<MaybeUninit<u8>>()
                        .as_ptr()
                        .add(range.source_offset),
                    replacement
                        .pointer()
                        .cast::<MaybeUninit<u8>>()
                        .as_ptr()
                        .add(range.destination_offset),
                    range.len,
                );
            }
        }
    }
    let old = replace(current, replacement);
    // SAFETY: All transferred representations now belong to the new record.
    unsafe { endpoint.release(old) };
    Ok(())
}

/// Checks the arithmetic and disjointness requirements of a resize mapping (C8).
///
/// Source offsets are bounded by the old grant; destinations by the new minimum. End offsets are allowed only for empty ranges. Nonempty
/// sources are pairwise disjoint, as are destinations; a destination may
/// overlap a source. This takes O(r²) time and no allocation. It does **not**
/// prove ownership, initialization, alignment or complete value transfer.
///
/// # Errors
/// Returns [`AllocError::corrupt_state`] on overflow, out-of-bounds offsets
/// or overlapping sources or destinations.
#[inline]
pub fn validate_resize_ranges(
    old: &LiveBlock,
    new: AllocGoal,
    ranges: &[ResizeRange],
) -> Result<(), AllocError> {
    validate_bounds(old.granted_len(), new.request().layout().size(), ranges)
}

#[inline]
fn validate_bounds(
    source: usize,
    destination: usize,
    ranges: &[ResizeRange],
) -> Result<(), AllocError> {
    for (index, range) in ranges.iter().enumerate() {
        let Some(source_end) = range.source_offset.checked_add(range.len) else {
            return Err(AllocError::corrupt_state());
        };
        let Some(destination_end) = range.destination_offset.checked_add(range.len) else {
            return Err(AllocError::corrupt_state());
        };
        if source_end > source || destination_end > destination {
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

#[cfg(all(test, feature = "diagnostic-events"))]
mod events_tests {
    use super::EventCount;

    #[test]
    fn arithmetic_and_peak_preserve_exact_max_and_sticky_overflow() {
        let mut count = EventCount::zero();
        count.add(usize::MAX);
        assert_eq!(count.value(), usize::MAX);
        assert!(!count.overflowed());
        count.add(1);
        assert!(count.overflowed());

        let mut peak = EventCount::zero();
        peak.observe_peak(Some(usize::MAX));
        assert_eq!(peak.value(), usize::MAX);
        assert!(!peak.overflowed());
        peak.observe_peak(None);
        peak.observe_peak(Some(1));
        assert_eq!(peak.value(), usize::MAX);
        assert!(peak.overflowed());
    }
}
