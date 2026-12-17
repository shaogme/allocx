//! Opt-in capacity is a property of a live owner, never of an address.

use core::{
    mem::{MaybeUninit, replace},
    ptr::{NonNull, copy_nonoverlapping},
    slice,
};

use crate::{AllocError, AllocRequest, Release, ResizeRange, validate_grant_ranges};

/// Invalid ceiling: smaller than the request, or larger than isize::MAX.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidCeiling;

/// An exact minimum request and a limit on optional additional storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrantGoal {
    request: AllocRequest,
    ceiling: usize,
}

/// One live, linear allocation record for an implementing endpoint.
///
/// No automatic release: the raw implementer must retain the complete endpoint
/// and move this record exactly once, including when both lengths are equal.
#[must_use]
#[derive(Debug)]
pub struct RawGrant {
    pointer: NonNull<u8>,
    request: AllocRequest,
    granted: usize,
}

impl GrantGoal {
    /// The ceiling is a byte count, not a second layout or a minimum.
    pub const fn try_new(request: AllocRequest, ceiling: usize) -> Result<Self, InvalidCeiling> {
        if ceiling < request.layout().size() || ceiling > isize::MAX as usize {
            return Err(InvalidCeiling);
        }
        Ok(Self { request, ceiling })
    }

    /// No access beyond the request; still uses the grant protocol.
    pub const fn exact(request: AllocRequest) -> Self {
        Self {
            request,
            ceiling: request.layout().size(),
        }
    }

    /// The minimum and exact request for routing and accounting.
    pub const fn request(self) -> AllocRequest {
        self.request
    }

    /// Maximum permitted accessible byte count.
    pub const fn ceiling(self) -> usize {
        self.ceiling
    }
}

impl RawGrant {
    /// Creates a record for an endpoint that controls the complete region.
    ///
    /// # Safety
    /// The endpoint must own one fresh, exclusive allocation satisfying
    /// [GrantEndpoint], including valid provenance over the entire grant.
    /// `request.layout().size() <= granted <= goal.ceiling()`. Never reconstruct
    /// a record from a narrow reborrow, integer address or ordinary block.
    pub const unsafe fn from_raw_parts(
        pointer: NonNull<u8>,
        request: AllocRequest,
        granted: usize,
    ) -> Self {
        Self {
            pointer,
            request,
            granted,
        }
    }

    /// Does not transfer ownership or establish initialization.
    pub const fn pointer(&self) -> NonNull<u8> {
        self.pointer
    }

    /// The only request that may retire this generation.
    pub const fn request(&self) -> AllocRequest {
        self.request
    }

    /// Accessible bytes, not a count of initialized bytes.
    pub const fn granted_len(&self) -> usize {
        self.granted
    }
}

/// Explicit authority over a contiguous prefix beyond the exact request.
///
/// # Safety
/// All of C1–C11 apply to the **entire** issued prefix. Success supplies
/// the original request unchanged, a length between its size and the ceiling,
/// and a correctly aligned pointer covering those bytes in one allocation.
/// No other live block, metadata or reclamation operation may touch them.
/// Neither bytes nor padding are presumed initialized. On error or unwind
/// retain the entire old record, contents and charges; do not leave a new
/// live block unowned. No unwind after commitment. Release is non-allocating
/// and non-unwinding. Moving the endpoint, sharing it and (where permitted)
/// crossing threads must preserve this domain, routing and accounting.
/// Ordinary release and resize cannot consume a grant, even when exact.
pub unsafe trait GrantEndpoint: Release {
    /// Requests uninitialized storage with an optional excess.
    ///
    /// # Safety
    /// Keep this endpoint valid and take sole responsibility for the
    /// complete result, including its grant-specific release obligation.
    unsafe fn try_allocate_grant(&self, goal: GrantGoal) -> Result<RawGrant, AllocError>;

    /// Retires one grant; does not destroy caller values.
    ///
    /// # Safety
    /// The exact current record must belong to this endpoint. There must
    /// be no competing access, outstanding reference or unretired value.
    unsafe fn release_grant(&self, current: RawGrant);

    /// Simultaneous range transfer. Success replaces the old authority,
    /// including at the same address. Derive new views from the new record.
    /// Invalid arithmetic must be rejected before moving any bytes.
    ///
    /// # Safety
    /// The record is the uniquely held, current grant from this endpoint.
    /// No references or concurrent access may remain. Preserve complete,
    /// properly aligned values including padding; retire all unmapped values.
    /// Opaque storage may contain uninitialized bytes. Each source must fit
    /// the old grant and each destination the new request; neither list may
    /// overlap itself. Do not use stale raw pointers after success.
    unsafe fn try_resize_grant(
        &self,
        current: &mut RawGrant,
        goal: GrantGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        // SAFETY: The caller supplies the unique owner and value obligations.
        unsafe { current.resize_via_copy(self, goal, ranges) }
    }
}

impl RawGrant {
    /// Replacement through this receiver, without calling its resize override.
    ///
    /// # Safety
    /// Same owner and value obligations as [GrantEndpoint::try_resize_grant].
    /// Only an endpoint implementing its own resize may select this path;
    /// never use it to bypass an outer budget, route or wrapper.
    pub unsafe fn resize_via_copy<A: GrantEndpoint + ?Sized>(
        &mut self,
        endpoint: &A,
        goal: GrantGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_grant_ranges(self, goal, ranges)?;
        // SAFETY: This function takes immediate ownership and all potentially
        // failing work has completed once the new record is in hand.
        let next = unsafe { endpoint.try_allocate_grant(goal)? };
        for part in ranges {
            if part.len != 0 {
                // SAFETY: Sources fit the old grant (not just its request),
                // destinations fit even a minimum-size result. C3 guarantees
                // disjoint generations; padding is transferred uninterpreted.
                unsafe {
                    copy_nonoverlapping(
                        self.pointer
                            .cast::<MaybeUninit<u8>>()
                            .as_ptr()
                            .add(part.source_offset),
                        next.pointer
                            .cast::<MaybeUninit<u8>>()
                            .as_ptr()
                            .add(part.destination_offset),
                        part.len,
                    );
                }
            }
        }
        let old = replace(self, next);
        // SAFETY: All mapped values now belong only to the replacement.
        unsafe { endpoint.release_grant(old) };
        Ok(())
    }
}

macro_rules! forward_grants {
    ($receiver:ty) => {
        // SAFETY: The borrow preserves the complete endpoint unchanged.
        unsafe impl<A: GrantEndpoint + ?Sized> GrantEndpoint for $receiver {
            unsafe fn try_allocate_grant(&self, goal: GrantGoal) -> Result<RawGrant, AllocError> {
                // SAFETY: Forward all caller obligations, including immediate ownership.
                unsafe { (**self).try_allocate_grant(goal) }
            }

            unsafe fn release_grant(&self, current: RawGrant) {
                // SAFETY: Same current grant and unique owner.
                unsafe { (**self).release_grant(current) }
            }

            unsafe fn try_resize_grant(
                &self,
                current: &mut RawGrant,
                goal: GrantGoal,
                ranges: &[ResizeRange],
            ) -> Result<(), AllocError> {
                // SAFETY: All value and mapping obligations are unchanged.
                unsafe { (**self).try_resize_grant(current, goal, ranges) }
            }
        }
    };
}

forward_grants!(&A);
forward_grants!(&mut A);

/// Unique owner of raw, possibly uninitialized bytes.
///
/// ```compile_fail,E0499
/// use allocx_core::grant::{GrantedBlock, GrantEndpoint, GrantGoal};
/// fn stale<A: GrantEndpoint>(b: &mut GrantedBlock<A>, goal: GrantGoal) {
///     let s = b.bytes_mut();
///     let _ = b.try_resize_prefix(goal, 0);
///     s[0].write(1);
/// }
/// ```
/// ```compile_fail,E0382
/// use allocx_core::grant::{GrantedBlock, GrantEndpoint};
/// fn duplicate<A: GrantEndpoint>(b: GrantedBlock<A>) { drop(b); drop(b); }
/// ```
/// ```compile_fail,E0594
/// use allocx_core::grant::{GrantedBlock, GrantEndpoint};
/// fn replace<A: GrantEndpoint>(b: &mut GrantedBlock<A>, a: A) { *b.allocator() = a; }
/// ```
/// ```compile_fail,E0277
/// use allocx_core::{Release, grant::{GrantedBlock, GrantGoal}};
/// fn ordinary(a: &dyn Release, goal: GrantGoal) { let _ = GrantedBlock::try_new_in(goal, a); }
/// ```
/// ```compile_fail,E0277
/// use allocx_core::grant::{GrantedBlock, GrantEndpoint};
/// fn send<T:Send>() {}
/// fn missing_bound<A:GrantEndpoint>() {send::<GrantedBlock<A>>();}
/// ```
pub struct GrantedBlock<A: GrantEndpoint> {
    live: Option<RawGrant>,
    allocator: A,
}

// SAFETY: Only the whole block moves, including the issuing endpoint.
// No typed values or borrowed views are sent by this byte-level owner.
unsafe impl<A: GrantEndpoint + Send> Send for GrantedBlock<A> {}

// SAFETY: Access to the payload requires exclusive access to the owner.
unsafe impl<A: GrantEndpoint + Sync> Sync for GrantedBlock<A> {}

impl<A: GrantEndpoint> GrantedBlock<A> {
    /// Returns the original handle as well as the failure on refusal.
    pub fn try_new_in(goal: GrantGoal, allocator: A) -> Result<Self, (AllocError, A)> {
        // SAFETY: On success the returned owner immediately takes the grant.
        match unsafe { allocator.try_allocate_grant(goal) } {
            Ok(live) => Ok(Self {
                live: Some(live),
                allocator,
            }),
            Err(e) => Err((e, allocator)),
        }
    }

    /// The endpoint cannot be exchanged separately from this block.
    pub const fn allocator(&self) -> &A {
        &self.allocator
    }

    /// Original allocation base, not a reborrow from an initialized view.
    pub fn pointer(&self) -> NonNull<u8> {
        self.record().pointer()
    }

    /// The exact request, not the accessible capacity.
    pub fn request(&self) -> AllocRequest {
        self.record().request()
    }

    /// Raw byte extent, not the initialized length.
    pub fn granted_len(&self) -> usize {
        self.record().granted_len()
    }

    /// Borrows the complete writable range without asserting initialization.
    pub fn bytes_mut(&mut self) -> &mut [MaybeUninit<u8>] {
        let current = self.record();
        // SAFETY: The owner is exclusive; the record covers a single
        // allocation and is bounded by isize::MAX.
        unsafe { slice::from_raw_parts_mut(current.pointer.cast().as_ptr(), current.granted) }
    }

    /// Preserves this many opaque prefix bytes, including any padding.
    /// An out-of-bounds prefix is rejected without calling the endpoint.
    pub fn try_resize_prefix(
        &mut self,
        goal: GrantGoal,
        keep_bytes: usize,
    ) -> Result<(), AllocError> {
        let current = self.live.as_mut().expect("live owner");
        let ranges = [ResizeRange {
            source_offset: 0,
            destination_offset: 0,
            len: keep_bytes,
        }];
        validate_grant_ranges(current, goal, &ranges)?;
        // SAFETY: No typed ownership or outstanding borrows; mapping checked.
        unsafe { self.allocator.try_resize_grant(current, goal, &ranges) }
    }

    fn record(&self) -> &RawGrant {
        self.live.as_ref().expect("live owner")
    }
}

impl<A: GrantEndpoint + ?Sized> GrantedBlock<&A> {
    /// Transfers the full record to a wrapper holding the very same borrow.
    ///
    /// # Safety
    /// The recipient must preserve this endpoint and take unique responsibility
    /// for the complete current grant. No references to the storage may remain.
    pub unsafe fn into_raw_grant(mut self) -> RawGrant {
        self.live.take().expect("live owner")
    }
}

impl<A: GrantEndpoint> Drop for GrantedBlock<A> {
    fn drop(&mut self) {
        if let Some(current) = self.live.take() {
            // SAFETY: The record is consumed once, before the endpoint drops.
            unsafe { self.allocator.release_grant(current) };
        }
    }
}
