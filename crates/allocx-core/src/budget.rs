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

/// Final ledger disposition, not a resource-operation result or permission to retry.
#[must_use]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettlementOutcome {
    /// The entire transition was applied; admission need not still be open.
    Applied,
    /// Admission was closed and the original amount moved wholly to uncertain.
    QuarantinedBadSplit,
    /// Attribution failed. Admission was closed; existing charges were not moved.
    UnattributedCorruption,
    /// Explicit opt-out. No accounting or validation claim is made.
    Untracked,
}

/// Instructions for a driver. This data is not authority to settle a ticket.
pub enum Settlement {
    /// Explicit opt-out: no original or validated split exists.
    Untracked,
    /// All reserved resources are known to be held.
    CommitAll,
    /// All reserved resources are known to be unused.
    ConfirmUnused,
    /// These parts were checked against this driver's immutable original amount.
    Parts {
        /// Confirmed holdings.
        held: BudgetCharge,
        /// Effects not confirmed absent.
        uncertain: BudgetCharge,
    },
    /// Stop admissions and quarantine the entire original if attributable, atomically.
    BadSplit,
}

/// Non-duplicable command created only by the Core reservation for its own driver.
pub struct Terminal(Settlement);

impl Terminal {
    /// Read the disposition. The returned data cannot be made into a new command.
    pub fn into_settlement(self) -> Settlement {
        self.0
    }
}

/// Backend state for exactly one admitted vector, not a second public settlement API.
///
/// # Safety
/// Keep the issuing account, owner, generation, cut and original charge immutable.
/// Return `None` only for explicit untracked operation. Never allocate, unwind,
/// or call client code (including in Drop). On Drop cancel an unstarted admission
/// or quarantine a started admission. Forgetting the driver must leave it charged.
/// In finish, disarm Drop and atomically perform exactly one terminal disposition
/// against that admission. Independently verify attribution and sufficient balances
/// before any mutation; failure closes admission without debiting a peer. BadSplit
/// must close admission in the very transaction that isolates the whole original.
/// Earlier closure/corruption must not preclude attributable cleanup. Report the
/// actual disposition; an untracked driver must always return Untracked.
pub unsafe trait HoldDriver: Sized {
    /// The originally admitted charge, or no coverage. Never a current balance.
    fn original(&self) -> Option<&BudgetCharge>;

    /// Mark possible resource effects before invoking the operation.
    fn mark_started(&mut self);

    /// Consume the unique admission. A terminal is not a transferable proof.
    ///
    /// # Safety
    /// Only use the terminal issued for this very driver by its reservation.
    unsafe fn finish(self, terminal: Terminal) -> SettlementOutcome;
}

/// Unique authority over one admission. No copies of the original charge are
/// stored here. Dropping delegates to the driver's unstarted/started policy.
#[must_use]
#[derive(Debug)]
pub struct Reservation<D: HoldDriver> {
    driver: D,
}

impl<D: HoldDriver> Reservation<D> {
    /// Issue a reservation after admission, without allocating or duplicating the charge.
    ///
    /// # Safety
    /// The driver must uniquely own exactly one whole admitted vector for its
    /// immutable account/generation/cut (or explicitly be untracked). Never
    /// issue multiple reservations for the same admission.
    pub unsafe fn from_admitted(driver: D) -> Self {
        Self { driver }
    }

    /// Mark an operation whose effects could survive failure or unwinding.
    pub fn mark_started(&mut self) {
        self.driver.mark_started();
    }

    /// Settle the confirmed and uncertain parts, refunding only the proven unused
    /// remainder. Bounds cannot establish whether the caller's evidence is true.
    #[inline]
    pub fn settle_parts(self, held: BudgetCharge, uncertain: BudgetCharge) -> SettlementOutcome {
        let disposition = match self.driver.original() {
            None => Settlement::Untracked,
            Some(original)
                if BudgetAxis::all().into_iter().all(|axis| {
                    let r = original.get(axis);
                    let h = held.get(axis);
                    h <= r && uncertain.get(axis) <= r - h
                }) =>
            {
                Settlement::Parts { held, uncertain }
            }
            Some(_) => Settlement::BadSplit,
        };
        self.finish(disposition)
    }

    /// Confirm the original amount was fully used.
    pub fn commit_all(self) -> SettlementOutcome {
        self.finish(Settlement::CommitAll)
    }

    /// Confirm that nothing was used. After start, an error alone is not evidence.
    pub fn confirm_unused(self) -> SettlementOutcome {
        self.finish(Settlement::ConfirmUnused)
    }

    fn finish(self, disposition: Settlement) -> SettlementOutcome {
        // SAFETY: This very reservation consumed itself; the private terminal
        // and driver cannot be detached or exchanged through any safe API.
        unsafe { self.driver.finish(Terminal(disposition)) }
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
    type Driver<'a>: HoldDriver
    where
        Self: 'a;

    /// # Errors
    /// Refuses unsupported charges or a vector that does not fit.
    fn try_hold(&self, charge: BudgetCharge) -> Result<Reservation<Self::Driver<'_>>, BudgetError>;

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
unsafe impl HoldDriver for Unmetered {
    fn original(&self) -> Option<&BudgetCharge> {
        None
    }

    fn mark_started(&mut self) {}

    unsafe fn finish(self, _: Terminal) -> SettlementOutcome {
        SettlementOutcome::Untracked
    }
}

// SAFETY: No accounting guarantee is offered and no accounting state exists.
unsafe impl<K: BudgetKind> BudgetPort<K> for Unmetered {
    type Driver<'a> = Self;

    fn try_hold(&self, _: BudgetCharge) -> Result<Reservation<Self>, BudgetError> {
        // SAFETY: Explicit opt-out, without any original or book state.
        Ok(unsafe { Reservation::from_admitted(Self) })
    }

    unsafe fn release(&self, _: BudgetCharge) {}

    unsafe fn quarantine(&self, _: BudgetCharge) {}

    unsafe fn resolve(&self, _: BudgetCharge, _: bool) {}

    fn corrupt(&self) {}
}

// SAFETY: Borrowing does not change the account or duplicate any charge.
unsafe impl<K: BudgetKind, P: BudgetPort<K> + ?Sized> BudgetPort<K> for &P {
    type Driver<'a>
        = P::Driver<'a>
    where
        Self: 'a;

    fn try_hold(&self, charge: BudgetCharge) -> Result<Reservation<Self::Driver<'_>>, BudgetError> {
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
