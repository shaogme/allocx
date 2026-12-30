//! Independent, one-issuance policies for typed sequence storage.
use core::{mem::size_of, num::NonZeroUsize};

use crate::{
    AllocError, AllocGoal, AllocRequest, Allocate, InPlaceResize, LiveBlock, LiveSlot, Release,
    ReserveError, ResizeRange, Trim, TrimError, TrimReport,
};

/// Selects the minimum element count to request, independently of byte authorization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Growth {
    /// Request the required element count without geometric padding.
    Minimum,
    /// Prefer twice the previous requested count, not twice the accessible capacity.
    Doubling,
    /// Prefer the previous requested count plus half that count rounded up.
    ThreeHalves,
}

/// Selects how many bytes the endpoint may authorize for a newly issued record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantPolicy {
    /// Authorize only the layout requested for this operation.
    Exact,
    /// Accept additional bytes if this endpoint can safely issue them.
    AllowExcess,
    /// Limit the entire grant. This is not a promise that the endpoint will grant the limit.
    Bounded {
        /// Maximum accessible bytes in this new record, including the requested bytes.
        max_bytes: usize,
    },
}

/// Combined preferences for one acquisition or resize. A no-op reserve never reissues a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReservePolicy {
    growth: Growth,
    grant: GrantPolicy,
}

/// Caps *new* authorizations at their requests, including slot issuance and in-place renewal.
/// Place it outside the complete endpoint chain to apply the cap before routing and accounting.
/// Retirement transparently forwards the original receipt. This policy is not a domain proof.
///
/// ```compile_fail,E0277
/// use allocx_core::{Domain, ExactOnly, Release, prove_same_domain};
/// fn distinct<A: Release>(d: &Domain<A>) {
///     let a = ExactOnly::new(d.handle());
///     let _ = prove_same_domain(&a, &d.handle());
/// }
/// ```
#[derive(Clone, Copy, Debug)]
#[repr(transparent)]
pub struct ExactOnly<A>(A);

impl GrantPolicy {
    /// Resolves the ceiling only after a nonzero, representable request has been selected.
    pub fn goal(self, request: AllocRequest) -> Result<AllocGoal, ReserveError> {
        let max_bytes = match self {
            Self::Exact => return Ok(request.exact()),
            Self::AllowExcess => isize::MAX as usize,
            Self::Bounded { max_bytes } => max_bytes.min(isize::MAX as usize),
        };
        request
            .with_ceiling(max_bytes)
            .map_err(|_| ReserveError::GrantCeilingTooSmall {
                requested_bytes: request.layout().size(),
                max_bytes,
            })
    }
}

impl ReservePolicy {
    /// Streaming sequence growth: geometric minimum and optional additional storage.
    pub const fn grow() -> Self {
        Self::new(Growth::Doubling, GrantPolicy::AllowExcess)
    }

    /// Geometric growth, authorizing exactly the selected request on each new issuance.
    pub const fn grow_exact() -> Self {
        Self::new(Growth::Doubling, GrantPolicy::Exact)
    }

    /// Known element count: request that count, accepting an explicit grant.
    pub const fn known() -> Self {
        Self::new(Growth::Minimum, GrantPolicy::AllowExcess)
    }

    /// Request and authorize just the required count on the next issuance.
    pub const fn exact() -> Self {
        Self::new(Growth::Minimum, GrantPolicy::Exact)
    }

    /// Combines independent growth and authorization decisions.
    pub const fn new(growth: Growth, grant: GrantPolicy) -> Self {
        Self { growth, grant }
    }

    /// Strategy selecting the minimum element count.
    pub const fn growth(self) -> Growth {
        self.growth
    }

    /// Strategy selecting the ceiling for that minimum.
    pub const fn grant(self) -> GrantPolicy {
        self.grant
    }

    /// Selects the request in elements. Call only for an acquisition, not merely to probe a
    /// sufficient existing grant. Oversized geometric preferences saturate, but needs never do.
    pub fn target<T>(self, required: usize, requested: usize) -> Result<usize, ReserveError> {
        if required == 0 || size_of::<T>() == 0 {
            return Ok(required);
        }
        let maximum = isize::MAX as usize / size_of::<T>();
        if required > maximum {
            return Err(ReserveError::CapacityOverflow);
        }
        let preferred = match self.growth {
            Growth::Minimum => return Ok(required),
            Growth::Doubling => requested.saturating_mul(2),
            Growth::ThreeHalves => requested.saturating_add(requested.div_ceil(2)),
        };
        Ok(preferred.max(4).min(maximum).max(required))
    }
}

impl<A> ExactOnly<A> {
    /// Restricts new issues from this entire endpoint, without touching existing records.
    pub const fn new(endpoint: A) -> Self {
        Self(endpoint)
    }

    /// Consumes the policy adapter and returns its original endpoint.
    pub fn into_inner(self) -> A {
        self.0
    }
}

// SAFETY: The original request reaches the same endpoint; an exact receipt meets every
// caller's ceiling and this stateless adapter never manufactures or edits a live record.
unsafe impl<A: Allocate> Allocate for ExactOnly<A> {
    #[inline]
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.0.try_allocate(goal.request().exact())
    }

    #[inline]
    fn try_allocate_zeroed(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.0.try_allocate_zeroed(goal.request().exact())
    }

    #[inline]
    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        _: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        // SAFETY: The slot is still uniquely vacant. None requests exact authorization.
        unsafe { self.0.try_allocate_into(request, None, slot) }
    }
}

// SAFETY: Neither the releasing domain nor the old record changes. The destination bound
// for every transfer is the unchanged new minimum, never the reduced ceiling.
unsafe impl<A: Release> Release for ExactOnly<A> {
    #[inline]
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: Forward the one complete receipt to its issuer.
        unsafe { self.0.release(current) }
    }

    #[inline]
    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        // SAFETY: Forward the original, uniquely live slot.
        unsafe { self.0.release_from(slot) }
    }

    #[inline]
    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        // SAFETY: Preserve source authority and mappings; restrict only the next authorization.
        unsafe { self.0.try_resize(current, next.request().exact(), ranges) }
    }
}

// SAFETY: Offered only when the underlying endpoint preserves address and provenance.
unsafe impl<A: InPlaceResize> InPlaceResize for ExactOnly<A> {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
    ) -> Result<(), AllocError> {
        // SAFETY: Same generation and minimum; a successful renewal is exact.
        unsafe { self.0.try_resize_in_place(current, next.request().exact()) }
    }
}

// SAFETY: The same exclusive borrow and unchanged reclamation target reach the issuer.
unsafe impl<A: Trim> Trim for ExactOnly<A> {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        self.0.try_trim(target_bytes)
    }
}
