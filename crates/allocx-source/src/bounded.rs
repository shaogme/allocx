//! A bound is useful only before acquisition. The offer keeps the source
//! exclusive until the corresponding acquisition or cancellation.
use allocx_core::{AllocRequest, BudgetCharge, BudgetKind, BudgetPort, Lease, Page};

use crate::{Extent, ExtentSource, ReclaimFree, SourceError, SourceOutcome};

/// A source that can predict a conservative **whole** lease length.
///
/// # Safety
/// Computing the bound must not acquire storage or activate pages. For an
/// exclusive borrow with no intervening operation, a successful acquisition
/// of that exact request must have length at most the reported bound, even
/// when callbacks can affect shared state. Returning an error for an unknown
/// bound is preferable to assuming the source returns the requested size.
pub unsafe trait BoundedExtentSource: ExtentSource {
    /// Maximum number of leased bytes, including any unused suffix.
    fn max_extent_len(&self, request: AllocRequest) -> Result<usize, SourceError>;
}

/// A non-replayable offer for one request from one exclusively borrowed
/// source. Dropping it without taking it creates no lease or charge.
#[must_use]
pub struct ExtentOffer<'a, S> {
    source: &'a mut S,
    request: AllocRequest,
    maximum: usize,
}

/// Charges whole source leases until the source has accepted their return.
/// The adapter deliberately does not itself offer another bounded cut.
/// Wrapping arbitrary unbounded sources is rejected at compile time.
///
/// ```compile_fail,E0277
/// use allocx_core::{BudgetPort, Lease};
/// use allocx_source::{BudgetedExtents, ExtentSource};
/// fn unbounded<S: ExtentSource, P: BudgetPort<Lease>>(s: S, p: P) {
///     let _ = BudgetedExtents::new(s, p);
/// }
/// ```
pub struct BudgetedExtents<S, P> {
    source: S,
    port: P,
    retained: usize,
}

impl<'a, S: BoundedExtentSource> ExtentOffer<'a, S> {
    /// Locks the source and the request together without taking a lease.
    pub fn prepare(source: &'a mut S, request: AllocRequest) -> Result<Self, SourceError> {
        let maximum = source.max_extent_len(request)?;
        if maximum < request.layout().size() {
            return Err(SourceError::CorruptState);
        }
        Ok(Self {
            source,
            request,
            maximum,
        })
    }

    /// Upper bound for this particular acquisition, not an actual holding.
    pub const fn max_len(&self) -> usize {
        self.maximum
    }

    /// Consumes this offer, rejecting a broken bound before publication.
    pub fn take(self) -> Result<Extent, SourceError> {
        let extent = self.source.try_acquire(self.request)?;
        if extent.len() > self.maximum {
            // SAFETY: The complete lease was just obtained and has no users.
            unsafe { self.source.release_extent(extent) };
            return Err(SourceError::CorruptState);
        }
        Ok(extent)
    }

    /// Charge a complete window page and its embedded prefix together.
    /// The owner must keep both charges until the entire original extent
    /// has been returned. A failure transfers neither the lease nor a charge.
    pub fn try_take_page<P: BudgetPort<Page>>(
        self,
        port: &P,
        prefix: usize,
    ) -> Result<Extent, SourceError> {
        if prefix > self.request.layout().size() {
            return Err(SourceError::Unsupported);
        }
        self.take_metered(port, prefix)
    }

    fn take_metered<K: BudgetKind, P: BudgetPort<K>>(
        self,
        port: &P,
        prefix: usize,
    ) -> Result<Extent, SourceError> {
        let mut ticket = port.try_hold(BudgetCharge::storage(self.maximum, prefix))?;
        ticket.mark_started();
        match self.take() {
            Ok(extent) => {
                let _ = ticket.settle_parts(
                    BudgetCharge::storage(extent.len(), prefix),
                    BudgetCharge::zero(),
                );
                Ok(extent)
            }
            Err(error) => {
                if error == SourceError::CorruptState {
                    port.corrupt();
                }
                // C4: no lease was transferred. Lower layers retain any
                // activation charges independently of this lease account.
                let _ = ticket.confirm_unused();
                Err(error)
            }
        }
    }
}

impl<S: BoundedExtentSource, P: BudgetPort<Lease>> BudgetedExtents<S, P> {
    /// Meter new leases only. Existing external leases are not imported.
    pub const fn new(source: S, port: P) -> Self {
        Self {
            source,
            port,
            retained: 0,
        }
    }

    /// Actual bytes in whole outstanding leases at this cut.
    pub const fn retained_bytes(&self) -> usize {
        self.retained
    }

    /// Recovers the issuing source and port only after all leases return.
    pub fn try_into_parts(self) -> SourceOutcome<(S, P), Self> {
        if self.retained == 0 {
            SourceOutcome::Released((self.source, self.port))
        } else {
            SourceOutcome::Busy(self)
        }
    }
}

// SAFETY: Lease identity, validity and lifetime are those of the unique
// issuing source. Neither the adapter nor its port can detach active leases.
// The port cannot allocate or unwind in the C5/C6 return path.
unsafe impl<S: BoundedExtentSource, P: BudgetPort<Lease>> ExtentSource for BudgetedExtents<S, P> {
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError> {
        let offer = ExtentOffer::prepare(&mut self.source, request).inspect_err(|error| {
            if *error == SourceError::CorruptState {
                self.port.corrupt();
            }
        })?;
        self.retained
            .checked_add(offer.max_len())
            .ok_or(SourceError::QuotaExceeded)?;
        let extent = offer.take_metered(&self.port, 0)?;
        self.retained += extent.len();
        Ok(extent)
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        let bytes = extent.len();
        let Some(remaining) = self.retained.checked_sub(bytes) else {
            self.port.corrupt();
            return;
        };
        // SAFETY: C5 provides the exact still-live extent, no derived
        // blocks remain, and we kept its original source. Only the source's
        // completed handoff authorizes release of this lease's exact cost.
        unsafe {
            self.source.release_extent(extent);
            self.port.release(BudgetCharge::storage(bytes, 0));
        }
        self.retained = remaining;
    }
}

// SAFETY: Only unleased storage can be reclaimed by S. No lease charge is
// affected by discarding, decommitting or reactivating such storage.
unsafe impl<S: BoundedExtentSource + ReclaimFree, P: BudgetPort<Lease>> ReclaimFree
    for BudgetedExtents<S, P>
{
    type Report = S::Report;
    type Error = S::Error;

    fn try_reclaim_free(&mut self, target: usize) -> Result<Self::Report, Self::Error> {
        self.source.try_reclaim_free(target)
    }
}
