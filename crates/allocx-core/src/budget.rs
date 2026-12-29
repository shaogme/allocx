//! Owner capabilities only. No global ledger, domain identity or implicit allocator.
use crate::AllocError;

/// Units are bytes except for the independent simultaneous-request count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum BudgetAxis {
    /// All live simultaneous requests at one allocation boundary.
    Overlap,
    /// Simultaneous allocation count at that same boundary.
    Blocks,
    /// Additional transactional staging, not final net growth.
    Transient,
    /// Whole backing storage at one declared cut.
    Retained,
    /// Explicit metadata storage covered by its owner.
    Metadata,
    /// Confirmed or conservatively reserved logical activation.
    Committed,
    /// Reserved virtual address space.
    Reservation,
}

/// The boundary whose owner can prove a particular resource transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BudgetCut {
    /// Allocator endpoint.
    Endpoint,
    /// Hash table skeleton and movement journal.
    Rebuild,
    /// Whole leased extents.
    Lease,
    /// Upstream page requests.
    Page,
    /// Explicit metadata storage covered by its owner.
    Metadata,
    /// Mapping and activation.
    Vm,
    /// Explicit transaction workspace.
    Transaction,
}

/// A slot binds to one cut for its entire generation.
pub trait BudgetKind: sealed::Kind {
    /// The unique owner category for this port.
    const CUT: BudgetCut;
}

/// Requests and controlled resize staging at a single allocation boundary.
#[derive(Debug)]
pub struct Endpoint;

/// New shell, migration scratch and table control bytes.
#[derive(Debug)]
pub struct Rebuild;

/// Complete extent leases, not requested prefixes.
#[derive(Debug)]
pub struct Lease;

/// Page requests with their embedded layout metadata.
#[derive(Debug)]
pub struct Page;

/// Explicit fixed, borrowed or allocated metadata.
#[derive(Debug)]
pub struct Metadata;

/// Address reservations, logical activations and page-state storage.
#[derive(Debug)]
pub struct Vm;

/// Temporary workspace reserved by an operation with a known plan.
#[derive(Debug)]
pub struct Transaction;

/// Fixed-size failure details belong to the call, not a mutable last-error slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BudgetError {
    /// Refused before the operation. Payloads are in the axis's units.
    Limit {
        /// Charging boundary.
        cut: BudgetCut,
        /// First insufficient dimension.
        axis: BudgetAxis,
        /// Additional amount sought.
        requested: usize,
        /// Balance available when rejected.
        available: usize,
    },
    /// Admission was explicitly stopped; outstanding charges may still be retired.
    Closed,
    /// No free registration or unused generation remains.
    MetadataExhausted,
    /// The requested owner cannot enforce this resource dimension.
    UnsupportedCoverage,
    /// An accounting invariant was violated. No new admission is safe.
    CorruptState,
}

/// Simultaneous charges. Dimensions can overlap and must not be summed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BudgetCharge {
    values: [usize; 7],
}

/// Exclusive reservation. Dropping before execution cancels it; dropping
/// after marking an uncertain operation conservatively quarantines it.
///
/// # Safety
/// Implementations must neither allocate, reenter client code nor unwind,
/// including on drop. Settlement consumes the reservation exactly once, never
/// refuses a valid settlement, and never refunds an unproven release.
pub unsafe trait BudgetHold: Sized {
    /// Before a call whose effects may survive unwinding or a partial failure.
    fn mark_started(&mut self);

    /// Transfer part to the owner, quarantine another part, cancel the rest.
    /// A split exceeding the reservation must fail closed.
    fn settle(self, held: BudgetCharge, uncertain: BudgetCharge);

    /// Settle just the confirmed part. The remaining balance was not consumed.
    fn commit(self, held: BudgetCharge) {
        self.settle(held, BudgetCharge::zero());
    }
}

/// First-party owners use one statically selected port per boundary.
/// Sharing an account does not confer authority to release another owner's
/// resources. The port and ledger must outlive all access to the resource.
///
/// # Safety
/// Operations including destruction must not allocate, unwind or call out to
/// clients. Grant a whole vector or none, serialize conflicting transitions,
/// and never forget pending, unreturned or uncertain resources on drop.
/// A violated accounting invariant must block admissions, not abort cleanup.
/// An implementation that makes no accounting claim may explicitly opt out
/// like [`Unmetered`]. No port itself proves C5 allocation-domain identity.
pub unsafe trait BudgetPort<K: BudgetKind> {
    /// An exclusive reservation borrowing this account.
    type Pending<'a>: BudgetHold
    where
        Self: 'a;

    /// # Errors
    /// Refuses unsupported charges or a vector that does not fit.
    fn try_hold(&self, charge: BudgetCharge) -> Result<Self::Pending<'_>, BudgetError>;

    /// Decrease confirmed holdings after a proven handoff or release.
    ///
    /// # Safety
    /// The caller owns the exact, still-held charges in this account and
    /// has already confirmed the corresponding resource is gone.
    unsafe fn release(&self, charge: BudgetCharge);

    /// Move held charges with an uncertain outcome into isolation.
    ///
    /// # Safety
    /// The caller owns the exact held charges; no previous handoff or
    /// quarantine has consumed them.
    unsafe fn quarantine(&self, charge: BudgetCharge);

    /// Move a quarantined charge back to held, or return it if gone.
    ///
    /// # Safety
    /// The caller owns the exact isolated charges and has confirmed whether
    /// they are still held. Lack of a response is not a release.
    unsafe fn resolve(&self, charge: BudgetCharge, retained: bool);

    /// Permanently stop new admissions after a detected invariant violation.
    fn corrupt(&self);
}

/// Zero-sized opt-out. This policy makes no accounting or coverage claim.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Unmetered;

mod sealed {
    pub trait Kind {}
}

macro_rules! kind {
    ($($type:ident),+) => {
        $(
            impl sealed::Kind for $type {}

            impl BudgetKind for $type {
                const CUT: BudgetCut = BudgetCut::$type;
            }
        )+
    };
}

kind!(Endpoint, Rebuild, Lease, Page, Metadata, Vm, Transaction);

impl BudgetAxis {
    /// All dimensions in deterministic refusal order.
    pub const fn all() -> [Self; 7] {
        [
            Self::Overlap,
            Self::Blocks,
            Self::Transient,
            Self::Retained,
            Self::Metadata,
            Self::Committed,
            Self::Reservation,
        ]
    }
}

impl BudgetError {
    /// Retains budget denials through wrappers and fallback chains.
    pub const fn alloc_error(self) -> AllocError {
        match self {
            Self::Closed | Self::Limit { .. } => AllocError::quota_exceeded(),
            Self::MetadataExhausted => AllocError::metadata_exhausted(),
            Self::UnsupportedCoverage => AllocError::unsupported_layout(),
            Self::CorruptState => AllocError::corrupt_state(),
        }
    }
}

impl BudgetCharge {
    /// No outstanding charges.
    pub const fn zero() -> Self {
        Self { values: [0; 7] }
    }

    /// Request lifetime charge in bytes and blocks.
    pub const fn overlap(bytes: usize, blocks: usize) -> Self {
        Self {
            values: [bytes, blocks, 0, 0, 0, 0, 0],
        }
    }

    /// Operation-scoped staging charge in bytes.
    pub const fn transient(bytes: usize) -> Self {
        Self::rebuild(bytes, 0)
    }

    /// Staging and its overlapping metadata charge.
    pub const fn rebuild(transient: usize, metadata: usize) -> Self {
        Self {
            values: [0, 0, transient, 0, metadata, 0, 0],
        }
    }

    /// Retained storage and embedded metadata.
    pub const fn storage(retained: usize, metadata: usize) -> Self {
        Self {
            values: [0, 0, 0, retained, metadata, 0, 0],
        }
    }

    /// Explicit metadata charge alone.
    pub const fn metadata(bytes: usize) -> Self {
        Self::storage(0, bytes)
    }

    /// Logical VM charges in bytes, not physical residency.
    pub const fn vm(reservation: usize, committed: usize, metadata: usize) -> Self {
        Self {
            values: [0, 0, 0, 0, metadata, committed, reservation],
        }
    }

    /// Return one dimension, without aggregating overlapping views.
    pub const fn get(self, axis: BudgetAxis) -> usize {
        self.values[axis as usize]
    }

    /// Combine repeated components without saturating any hard balance.
    pub fn checked_add(mut self, other: Self) -> Option<Self> {
        for (value, extra) in self.values.iter_mut().zip(other.values) {
            *value = value.checked_add(extra)?;
        }
        Some(self)
    }

    /// Check the owner role before admitting any part of a vector.
    pub fn supported_by(self, cut: BudgetCut) -> bool {
        BudgetAxis::all().into_iter().all(|axis| {
            self.get(axis) == 0
                || match axis {
                    BudgetAxis::Overlap | BudgetAxis::Blocks => cut == BudgetCut::Endpoint,
                    BudgetAxis::Transient => matches!(
                        cut,
                        BudgetCut::Endpoint | BudgetCut::Rebuild | BudgetCut::Transaction
                    ),
                    BudgetAxis::Retained => matches!(cut, BudgetCut::Lease | BudgetCut::Page),
                    BudgetAxis::Metadata => cut != BudgetCut::Endpoint,
                    BudgetAxis::Committed | BudgetAxis::Reservation => cut == BudgetCut::Vm,
                }
        })
    }
}

// SAFETY: The explicit opt-out has no ledger or side effects.
unsafe impl BudgetHold for Unmetered {
    fn mark_started(&mut self) {}

    fn settle(self, _: BudgetCharge, _: BudgetCharge) {}
}

// SAFETY: No accounting guarantee is offered and no accounting state exists.
unsafe impl<K: BudgetKind> BudgetPort<K> for Unmetered {
    type Pending<'a> = Self;

    fn try_hold(&self, _: BudgetCharge) -> Result<Self, BudgetError> {
        Ok(Self)
    }

    unsafe fn release(&self, _: BudgetCharge) {}

    unsafe fn quarantine(&self, _: BudgetCharge) {}

    unsafe fn resolve(&self, _: BudgetCharge, _: bool) {}

    fn corrupt(&self) {}
}

// SAFETY: Borrowing does not change the account or duplicate any charge.
unsafe impl<K: BudgetKind, P: BudgetPort<K> + ?Sized> BudgetPort<K> for &P {
    type Pending<'a>
        = P::Pending<'a>
    where
        Self: 'a;

    fn try_hold(&self, charge: BudgetCharge) -> Result<Self::Pending<'_>, BudgetError> {
        (**self).try_hold(charge)
    }

    unsafe fn release(&self, charge: BudgetCharge) {
        // SAFETY: Same owner's exact charge and preconditions.
        unsafe { (**self).release(charge) }
    }

    unsafe fn quarantine(&self, charge: BudgetCharge) {
        // SAFETY: Same owner's exact charge and preconditions.
        unsafe { (**self).quarantine(charge) }
    }

    unsafe fn resolve(&self, charge: BudgetCharge, retained: bool) {
        // SAFETY: Same owner's exact charge and proof of outcome.
        unsafe { (**self).resolve(charge, retained) }
    }

    fn corrupt(&self) {
        (**self).corrupt();
    }
}
