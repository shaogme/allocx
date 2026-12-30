use allocx_core::{
    AllocError, AllocGoal, Allocate, BudgetCharge, BudgetError, BudgetPort, Endpoint,
    InPlaceResize, Inspect, InspectNodeIndex, InspectOutput, LiveBlock, MemoryStats, Release,
    ResizeRange, Trim, TrimError, TrimReport, replace_via_copy, validate_resize_ranges,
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
    pub fn try_allocate_detailed(&self, request: AllocGoal) -> Result<LiveBlock, AdmissionError> {
        let amount = BudgetCharge::overlap(request.request().layout().size(), 1);
        let reserved = self.port.try_hold(amount).map_err(AdmissionError::Budget)?;
        let ptr = self
            .inner
            .try_allocate(request)
            .map_err(AdmissionError::Inner)?;
        let _ = reserved.commit_all();
        Ok(ptr)
    }
}

// SAFETY: The admission does not transform or publish a pointer before
// allocation. C4 errors and unwind cancel only this pending charge.
unsafe impl<A: Release, P: BudgetPort<Endpoint>> Allocate for Overlap<A, P> {
    fn try_allocate(&self, request: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.try_allocate_detailed(request)
            .map_err(AdmissionError::alloc_error)
    }
}

// SAFETY: Every release and move stays in one immutable pipeline. The new
// allocation is independently charged while the old block is still held.
unsafe impl<A: Release, P: BudgetPort<Endpoint>> Release for Overlap<A, P> {
    unsafe fn release(&self, current: LiveBlock) {
        let request = current.request();
        // SAFETY: C5 identifies this exact live request, delivered above.
        unsafe { self.inner.release(current) };
        // SAFETY: The downstream accepted exactly the block now retired.
        unsafe {
            self.port
                .release(BudgetCharge::overlap(request.layout().size(), 1))
        };
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_resize_ranges(current, next, ranges)?;
        let _workspace = self
            .port
            .try_hold(BudgetCharge::transient(next.request().layout().size()))
            .map_err(BudgetError::alloc_error)?;
        // SAFETY: All ownership and typed transfer preconditions are retained.
        // Re-enter this wrapper, not the inner's unpredictable resize routine.
        unsafe { replace_via_copy(self, current, next, ranges) }
    }
}

// SAFETY: The explicit stronger proof excludes even a hidden scratch block.
// No arbitrary range rearrangement is forwarded to this prefix-only path.
unsafe impl<A: NoStageResize, P: BudgetPort<Endpoint>> InPlaceResize for Overlap<A, P> {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
    ) -> Result<(), AllocError> {
        let before = current.request().layout().size();
        let after = next.request().layout().size();
        if after > before {
            let delta = BudgetCharge::overlap(after - before, 0);
            let hold = self
                .port
                .try_hold(delta)
                .map_err(BudgetError::alloc_error)?;
            // SAFETY: Same live owner, exact request and prefix preconditions.
            unsafe { self.inner.try_resize_in_place(current, next)? };
            let _ = hold.commit_all();
        } else {
            // SAFETY: Same conditions as above; no charge changes until success.
            unsafe { self.inner.try_resize_in_place(current, next)? };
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
