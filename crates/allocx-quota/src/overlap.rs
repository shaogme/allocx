use core::ptr::NonNull;

use allocx_core::{
    AllocError, AllocRequest, Allocate, BudgetCharge, BudgetError, BudgetHold, BudgetPort,
    Endpoint, InPlaceResize, Inspect, InspectNodeIndex, InspectOutput, MemoryStats, Release,
    ResizeRange, Trim, TrimError, TrimReport,
    grant::{GrantEndpoint, GrantGoal, RawGrant},
    validate_grant_ranges, validate_resize_ranges,
};

/// Why an admission failed. The ordinary allocation trait preserves the
/// category; this direct entry also provides the exact rejected dimension.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdmissionError {
    /// No downstream allocation was attempted.
    Budget(BudgetError),
    /// Admission succeeded but the inner endpoint refused the request.
    Inner(AllocError),
}

/// Bounds all requests coexisting at this endpoint, even during moves.
///
/// Experimental, explicit admission path: choose this for a hard overlap
/// bound, not as a cost-free replacement for a logical quota.
///
/// This is not a bound on inner padding, retained storage or RSS. Unified
/// resize always allocates a replacement through this wrapper, including
/// when shrinking. The separate explicit copy helper presents two ordinary
/// requests and is subject to O but not an inferred transaction S.
///
/// ```
/// use allocx_core::Endpoint;
/// use allocx_quota::{Book, BudgetLimits, Overlap, Quota, QuotaLimits};
/// fn wrap<A: allocx_core::Release>(inner: A) {
///     let book = Book::<1>::new(BudgetLimits::unlimited()
///         .with_overlap(160, 2).with_transient(96));
///     let endpoint = Overlap::new(inner, book.bind::<Endpoint>().unwrap());
///     let quota = Quota::new(endpoint, QuotaLimits::new(96, 1));
///     // A 64 -> 96 byte replacement fits all three limits.
/// }
/// ```
pub struct Overlap<A, P> {
    inner: A,
    port: P,
}

/// An explicit proof for prefix-only resizing without an additional block.
///
/// # Safety
/// In addition to the in-place contract, the inner operation must not
/// allocate temporary storage or replace a live block on any branch,
/// including a failed resize. Merely preserving the address is insufficient.
pub unsafe trait NoStageResize: InPlaceResize {}

// SAFETY: A shared reference forwards the stronger promise unchanged.
unsafe impl<A: NoStageResize + ?Sized> NoStageResize for &A {}

impl AdmissionError {
    /// Project the detailed failure onto the ordinary allocation contract.
    pub const fn alloc_error(self) -> AllocError {
        match self {
            Self::Budget(error) => error.alloc_error(),
            Self::Inner(error) => error,
        }
    }
}

impl<A: Release, P: BudgetPort<Endpoint>> Overlap<A, P> {
    /// Bind an empty endpoint. Existing live blocks cannot be imported.
    pub const fn new(inner: A, port: P) -> Self {
        Self { inner, port }
    }

    /// Request a fresh block while preserving a budget rejection's detail.
    pub fn try_allocate_detailed(
        &self,
        request: AllocRequest,
    ) -> Result<NonNull<u8>, AdmissionError> {
        let amount = BudgetCharge::overlap(request.layout().size(), 1);
        let reserved = self.port.try_hold(amount).map_err(AdmissionError::Budget)?;
        let ptr = self
            .inner
            .try_allocate(request)
            .map_err(AdmissionError::Inner)?;
        reserved.commit(amount);
        Ok(ptr)
    }
}

// SAFETY: The admission does not transform or publish a pointer before
// allocation. C4 errors and unwind cancel only this pending charge.
unsafe impl<A: Release, P: BudgetPort<Endpoint>> Allocate for Overlap<A, P> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.try_allocate_detailed(request)
            .map_err(AdmissionError::alloc_error)
    }
}

// SAFETY: Every release and move stays in one immutable pipeline. The new
// allocation is independently charged while the old block is still held.
unsafe impl<A: Release, P: BudgetPort<Endpoint>> Release for Overlap<A, P> {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: C5 identifies this exact live request, delivered above.
        unsafe { self.inner.release(pointer, request) };
        // SAFETY: The downstream accepted exactly the block now retired.
        unsafe {
            self.port
                .release(BudgetCharge::overlap(request.layout().size(), 1))
        };
    }

    unsafe fn try_resize(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        validate_resize_ranges(old, new, ranges)?;
        let _workspace = self
            .port
            .try_hold(BudgetCharge::transient(new.layout().size()))
            .map_err(BudgetError::alloc_error)?;
        // SAFETY: All ownership and typed transfer preconditions are retained.
        // Re-enter this wrapper, not the inner's unpredictable resize routine.
        unsafe { self.try_resize_via_allocate_copy_release(pointer, old, new, ranges) }
    }
}

// SAFETY: The explicit stronger proof excludes even a hidden scratch block.
// No arbitrary range rearrangement is forwarded to this prefix-only path.
unsafe impl<A: NoStageResize, P: BudgetPort<Endpoint>> InPlaceResize for Overlap<A, P> {
    unsafe fn try_resize_in_place(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<(), AllocError> {
        let before = old.layout().size();
        let after = new.layout().size();
        if after > before {
            let delta = BudgetCharge::overlap(after - before, 0);
            let hold = self
                .port
                .try_hold(delta)
                .map_err(BudgetError::alloc_error)?;
            // SAFETY: Same live owner, exact request and prefix preconditions.
            unsafe { self.inner.try_resize_in_place(pointer, old, new)? };
            hold.commit(delta);
        } else {
            // SAFETY: Same conditions as above; no charge changes until success.
            unsafe { self.inner.try_resize_in_place(pointer, old, new)? };
            // SAFETY: The former excess is no longer outstanding.
            unsafe { self.port.release(BudgetCharge::overlap(before - after, 0)) };
        }
        Ok(())
    }
}

// SAFETY: The explicit in-place operation has no temporary storage or replacement.
unsafe impl<A: NoStageResize, P: BudgetPort<Endpoint>> NoStageResize for Overlap<A, P> {}

// SAFETY: Maintenance cannot change any request's logical lifetime.
unsafe impl<A: Release + Trim, P: BudgetPort<Endpoint>> Trim for Overlap<A, P> {
    fn try_trim(&mut self, target: usize) -> Result<TrimReport, TrimError> {
        self.inner.try_trim(target)
    }
}

impl<A: Inspect, P> Inspect for Overlap<A, P> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        // The book can include other endpoints. It is independently inspectable,
        // not a source of per-endpoint live-request or retention statistics.
        if let Some(node) = output.push_node(
            "allocx-quota::Overlap",
            None,
            parent,
            MemoryStats::default(),
        ) {
            self.inner.inspect(output, Some(node));
        }
    }
}

// SAFETY: O is charged for the full request of each simultaneous block;
// S covers the replacement request. Neither pretends to limit slack or RSS.
unsafe impl<A: GrantEndpoint, P: BudgetPort<Endpoint>> GrantEndpoint for Overlap<A, P> {
    unsafe fn try_allocate_grant(&self, goal: GrantGoal) -> Result<RawGrant, AllocError> {
        let amount = BudgetCharge::overlap(goal.request().layout().size(), 1);
        let hold = self
            .port
            .try_hold(amount)
            .map_err(BudgetError::alloc_error)?;
        // SAFETY: Same exact request and grant on an immutable pipeline.
        let current = unsafe { self.inner.try_allocate_grant(goal)? };
        hold.commit(amount);
        Ok(current)
    }

    unsafe fn release_grant(&self, current: RawGrant) {
        let amount = BudgetCharge::overlap(current.request().layout().size(), 1);
        // SAFETY: Retire once on the issuing endpoint and release its O charge.
        unsafe {
            self.inner.release_grant(current);
            self.port.release(amount);
        }
    }

    unsafe fn try_resize_grant(
        &self,
        current: &mut RawGrant,
        goal: GrantGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_grant_ranges(current, goal, ranges)?;
        let _workspace = self
            .port
            .try_hold(BudgetCharge::transient(goal.request().layout().size()))
            .map_err(BudgetError::alloc_error)?;
        // SAFETY: Replacement must go through this wrapper to charge both
        // generations, never through the inner endpoint's fast path.
        unsafe { current.resize_via_copy(self, goal, ranges) }
    }
}
