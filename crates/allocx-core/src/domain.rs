use core::ptr::{NonNull, eq};

use crate::{
    AllocError, AllocRequest, Allocate, InPlaceResize, Inspect, InspectNodeIndex, InspectOutput,
    Release, ResizeRange,
    grant::{GrantEndpoint, GrantGoal, RawGrant},
};

// These types are not re-exported; requiring a key also hides the method
// from callers that know only the public supertrait bound.
pub struct Access(());

pub struct Stamp {
    _identity: u8,
}

pub trait Sealed {
    fn stamp(&self, key: Access) -> &Stamp;
}

/// A shared anchor for one complete, stable allocator endpoint.
///
/// Apply routing, accounting, caching and synchronization *before* anchoring.
/// A borrowed endpoint is supported. Every call to [`Domain::new`] makes a
/// distinct anchor, even when passed the same reference twice. The anchor
/// neither clones its endpoint nor provides mutable access to it.
///
/// ```
/// use allocx_core::{Domain, Release, prove_same_domain};
///
/// fn share(a: &dyn Release) {
///     let root = Domain::new(a);
///     let other = Domain::new(a);
///     assert!(prove_same_domain(&root.handle(), &root.handle()).is_some());
///     assert!(prove_same_domain(&root.handle(), &other.handle()).is_none());
/// }
/// ```
pub struct Domain<A: Release> {
    stamp: Stamp,
    endpoint: A,
}

/// A one-reference allocation handle borrowed from a [`Domain`].
///
/// Copying the handle never calls the endpoint's `Clone`. It can be shared
/// between threads only if the endpoint itself is `Sync`. The handle cannot
/// grant exclusive maintenance access (in particular, it does not implement
/// [`Trim`](crate::Trim)).
pub struct DomainRef<'d, A: Release> {
    root: &'d Domain<A>,
}

/// A sealed, dynamically dispatchable handle with verifiable domain membership.
///
/// Implemented only for [`DomainRef`] and shared or mutable references to
/// members. Erasing to `dyn DomainMember` retains this capability; erasing
/// to `dyn Release` or wrapping a handle in a new policy does not.
pub trait DomainMember: Release + Sealed {}

/// Evidence for these two borrowed handles, not a reusable domain identifier.
///
/// Only [`prove_same_domain`](crate::prove_same_domain) constructs this value.
/// It never proves block liveness, ownership, request identity or uniqueness.
#[must_use]
pub struct SameDomain<'a, D: ?Sized, S: ?Sized> {
    _destination: &'a D,
    _source: &'a S,
}

impl<A: Release> Domain<A> {
    /// Anchors the complete endpoint. No global identity or heap is required.
    pub fn new(endpoint: A) -> Self {
        Self {
            stamp: Stamp { _identity: 0 },
            endpoint,
        }
    }

    /// Borrows this anchor without copying or cloning the endpoint.
    pub fn handle(&self) -> DomainRef<'_, A> {
        DomainRef { root: self }
    }
}

impl<A: Release> Copy for DomainRef<'_, A> {}

impl<A: Release> Clone for DomainRef<'_, A> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<A: Release> Sealed for DomainRef<'_, A> {
    fn stamp(&self, _: Access) -> &Stamp {
        &self.root.stamp
    }
}

impl<A: Release> DomainMember for DomainRef<'_, A> {}

impl<M: DomainMember + ?Sized> Sealed for &M {
    fn stamp(&self, key: Access) -> &Stamp {
        M::stamp(self, key)
    }
}

impl<M: DomainMember + ?Sized> DomainMember for &M {}

impl<M: DomainMember + ?Sized> Sealed for &mut M {
    fn stamp(&self, key: Access) -> &Stamp {
        M::stamp(self, key)
    }
}

impl<M: DomainMember + ?Sized> DomainMember for &mut M {}

impl<'a, D: DomainMember + ?Sized, S: DomainMember + ?Sized> SameDomain<'a, D, S> {
    pub(crate) fn check(destination: &'a D, source: &'a S) -> Option<Self> {
        // Distinct live anchors have disjoint, non-zero-sized stamps, even
        // for ZST endpoints. Compare thin references, never vtables or data
        // values. Both borrows preclude address reuse while the proof lives.
        let dst = destination.stamp(Access(()));
        let src = source.stamp(Access(()));
        eq(dst, src).then_some(Self {
            _destination: destination,
            _source: source,
        })
    }
}

// SAFETY: Each copy forwards the unmodified request to the very same
// borrowed, immovable endpoint, preserving C1–C4, C7, C10 and C11.
unsafe impl<A: Release> Allocate for DomainRef<'_, A> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.root.endpoint.try_allocate(request)
    }
}

// SAFETY: All handles sharing a stamp use the identical outer endpoint for
// the complete lifetime of each borrow, preserving C5, C6 and C8.
unsafe impl<A: Release> Release for DomainRef<'_, A> {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller supplies unique ownership and the exact live request.
        unsafe { self.root.endpoint.release(pointer, request) }
    }

    unsafe fn try_resize(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: Owner and ranges are unchanged. Forward the entire operation
        // so optimizations and net-growth accounting stay at the same layer.
        unsafe { self.root.endpoint.try_resize(pointer, old, new, ranges) }
    }
}

// SAFETY: In-place support is never synthesized; the endpoint preserves provenance.
unsafe impl<A: InPlaceResize> InPlaceResize for DomainRef<'_, A> {
    unsafe fn try_resize_in_place(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<(), AllocError> {
        // SAFETY: The caller's original request and ownership apply unchanged.
        unsafe { self.root.endpoint.try_resize_in_place(pointer, old, new) }
    }
}

impl<A: Release + Inspect> Inspect for DomainRef<'_, A> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        self.root.endpoint.inspect(output, parent);
    }
}

// SAFETY: Every handle borrows the identical anchored endpoint. No domain
// certificate is used to infer liveness, authorization or initialization.
unsafe impl<A: GrantEndpoint> GrantEndpoint for DomainRef<'_, A> {
    unsafe fn try_allocate_grant(&self, goal: GrantGoal) -> Result<RawGrant, AllocError> {
        // SAFETY: Transfer the full result directly to the owner.
        unsafe { self.root.endpoint.try_allocate_grant(goal) }
    }

    unsafe fn release_grant(&self, current: RawGrant) {
        // SAFETY: Same anchored domain, sole current record.
        unsafe { self.root.endpoint.release_grant(current) }
    }

    unsafe fn try_resize_grant(
        &self,
        current: &mut RawGrant,
        goal: GrantGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        // SAFETY: Forward the complete transaction without changing the ranges.
        unsafe { self.root.endpoint.try_resize_grant(current, goal, ranges) }
    }
}
