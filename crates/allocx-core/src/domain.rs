use core::{marker::PhantomData, num::NonZeroUsize, ptr::eq};

use crate::{
    AllocError, AllocGoal, AllocRequest, Allocate, InPlaceResize, Inspect, InspectNodeIndex,
    InspectOutput, LiveBlock, LiveSlot, Release, ResizeRange,
};

// These types are not re-exported; requiring a key also hides the method
// from callers that know only the public supertrait bound.
pub struct Access(());

pub struct Stamp {
    _identity: u8,
}

pub trait Sealed {
    fn stamp(&self, key: Access) -> &Stamp;

    fn matches_stamp(&self, other: &Stamp, key: Access) -> bool {
        eq(self.stamp(key), other)
    }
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

/// A role-specific handle to the same complete endpoint as its [`DomainRef`].
///
/// Construct it with [`DomainRef::tagged`]. No `Tag` value is stored, created
/// or dropped. The tag does not participate in domain proofs or change which
/// endpoint receives an operation. Like the original handle, this type is
/// `Copy` and is `Send + Sync` when the endpoint is `Sync`.
pub struct TaggedDomainRef<'d, A: Release, Tag> {
    inner: DomainRef<'d, A>,
    tag: PhantomData<fn() -> Tag>,
}

/// A sealed, dynamically dispatchable handle with verifiable domain membership.
///
/// Implemented only for [`DomainRef`], [`TaggedDomainRef`], and shared or
/// mutable references to members. Erasing to `dyn DomainMember` keeps this
/// capability; erasing to `dyn Release` or installing a new policy does not.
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

impl<'d, A: Release> DomainRef<'d, A> {
    /// Distinguishes a role in the type system without changing the borrowed
    /// endpoint. Tagging is not a way to attach behavior or bypass a policy.
    ///
    /// ```
    /// use allocx_core::{Domain, Release, prove_same_domain};
    ///
    /// enum Parse {}
    /// enum Output {}
    ///
    /// fn process(endpoint: &dyn Release) {
    ///     let root = Domain::new(endpoint);
    ///     let parse = root.handle().tagged::<Parse>();
    ///     let output = root.handle().tagged::<Output>();
    ///     assert!(prove_same_domain(&parse, &output).is_some());
    /// }
    /// ```
    pub fn tagged<Tag>(self) -> TaggedDomainRef<'d, A, Tag> {
        TaggedDomainRef {
            inner: self,
            tag: PhantomData,
        }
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

impl<A: Release, Tag> Copy for TaggedDomainRef<'_, A, Tag> {}

impl<A: Release, Tag> Clone for TaggedDomainRef<'_, A, Tag> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<A: Release, Tag> Sealed for TaggedDomainRef<'_, A, Tag> {
    fn stamp(&self, key: Access) -> &Stamp {
        self.inner.stamp(key)
    }
}

impl<A: Release, Tag> DomainMember for TaggedDomainRef<'_, A, Tag> {}

impl<M: DomainMember + ?Sized> Sealed for &M {
    fn stamp(&self, key: Access) -> &Stamp {
        M::stamp(self, key)
    }

    fn matches_stamp(&self, other: &Stamp, key: Access) -> bool {
        M::matches_stamp(self, other, key)
    }
}

impl<M: DomainMember + ?Sized> DomainMember for &M {}

impl<M: DomainMember + ?Sized> Sealed for &mut M {
    fn stamp(&self, key: Access) -> &Stamp {
        M::stamp(self, key)
    }

    fn matches_stamp(&self, other: &Stamp, key: Access) -> bool {
        M::matches_stamp(self, other, key)
    }
}

impl<M: DomainMember + ?Sized> DomainMember for &mut M {}

impl<'a, D: DomainMember + ?Sized, S: DomainMember + ?Sized> SameDomain<'a, D, S> {
    pub(crate) fn check(destination: &'a D, source: &'a S) -> Option<Self> {
        // Distinct live anchors have disjoint, non-zero-sized stamps, even
        // for ZST endpoints. Compare thin references, never vtables or data
        // values. Both borrows preclude address reuse while the proof lives.
        let dst = destination.stamp(Access(()));
        source.matches_stamp(dst, Access(())).then_some(Self {
            _destination: destination,
            _source: source,
        })
    }
}

// SAFETY: Each copy forwards the unmodified request to the very same
// borrowed, immovable endpoint, preserving C1–C4, C7, C10 and C11.
unsafe impl<A: Release> Allocate for DomainRef<'_, A> {
    #[inline(always)]
    fn try_allocate(&self, request: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.root.endpoint.try_allocate(request)
    }

    #[inline(always)]
    fn try_allocate_zeroed(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.root.endpoint.try_allocate_zeroed(goal)
    }

    #[inline(always)]
    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        ceiling: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        // SAFETY: The same validated goal and vacant slot reach the anchored endpoint.
        unsafe { self.root.endpoint.try_allocate_into(request, ceiling, slot) }
    }
}

// SAFETY: All handles sharing a stamp use the identical outer endpoint for
// the complete lifetime of each borrow, preserving C5, C6 and C8.
unsafe impl<A: Release> Release for DomainRef<'_, A> {
    #[inline(always)]
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: The caller supplies unique ownership and the exact live request.
        unsafe { self.root.endpoint.release(current) }
    }

    #[inline(always)]
    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        // SAFETY: This is the same original issuer for every handle from the anchor.
        unsafe { self.root.endpoint.release_from(slot) }
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        new: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        // SAFETY: Owner and ranges are unchanged. Forward the entire operation
        // so optimizations and net-growth accounting stay at the same layer.
        unsafe { self.root.endpoint.try_resize(current, new, ranges) }
    }
}

// SAFETY: In-place support is never synthesized; the endpoint preserves provenance.
unsafe impl<A: InPlaceResize> InPlaceResize for DomainRef<'_, A> {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        new: AllocGoal,
    ) -> Result<(), AllocError> {
        // SAFETY: The caller's original request and ownership apply unchanged.
        unsafe { self.root.endpoint.try_resize_in_place(current, new) }
    }
}

impl<A: Release + Inspect> Inspect for DomainRef<'_, A> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        self.root.endpoint.inspect(output, parent);
    }
}

// SAFETY: The tag has no behavior; only the borrowed issuer receives the goal
// or vacant slot, with its original ceiling and full zeroing contract.
unsafe impl<A: Release, Tag> Allocate for TaggedDomainRef<'_, A, Tag> {
    #[inline(always)]
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.inner.try_allocate(goal)
    }

    #[inline(always)]
    fn try_allocate_zeroed(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.inner.try_allocate_zeroed(goal)
    }

    #[inline(always)]
    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        ceiling: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        // SAFETY: The slot is vacant and the request and ceiling are unchanged.
        unsafe { self.inner.try_allocate_into(request, ceiling, slot) }
    }
}

// SAFETY: The original complete endpoint is held for the same borrow; each
// terminal operation or resize is forwarded once without replacing the route.
unsafe impl<A: Release, Tag> Release for TaggedDomainRef<'_, A, Tag> {
    #[inline(always)]
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: The caller transfers the unique current record to this issuer.
        unsafe { self.inner.release(current) }
    }

    #[inline(always)]
    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        // SAFETY: Same owner and slot, retired by the original endpoint.
        unsafe { self.inner.release_from(slot) }
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        new: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        // SAFETY: These are the original owner, goal, and complete byte mapping.
        unsafe { self.inner.try_resize(current, new, ranges) }
    }
}

// SAFETY: Only an endpoint implementing this stronger contract can receive
// the operation; the tag introduces no replacement or alternative path.
unsafe impl<A: InPlaceResize, Tag> InPlaceResize for TaggedDomainRef<'_, A, Tag> {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        new: AllocGoal,
    ) -> Result<(), AllocError> {
        // SAFETY: The exclusive live record and goal reach their original issuer.
        unsafe { self.inner.try_resize_in_place(current, new) }
    }
}

impl<A: Release + Inspect, Tag> Inspect for TaggedDomainRef<'_, A, Tag> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        self.inner.inspect(output, parent);
    }
}
