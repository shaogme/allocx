//! Opt-in capacity is a property of a live owner, never of an address.

use core::{
    mem::{ManuallyDrop, MaybeUninit},
    num::NonZeroUsize,
    ptr::{self, NonNull},
    slice,
};

use crate::{AllocError, AllocRequest, Release, ResizeRange, validate_resize_ranges};

/// Invalid ceiling: smaller than the request, or larger than isize::MAX.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidCeiling;

/// An exact minimum request and a limit on optional additional storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllocGoal {
    request: AllocRequest,
    ceiling: usize,
}

/// One live, linear allocation record for an implementing endpoint.
///
/// No automatic release: the raw implementer must retain the complete endpoint
/// and move this record exactly once, including when both lengths are equal.
///
/// ```compile_fail,E0382
/// use allocx_core::{LiveBlock, Release};
/// unsafe fn duplicate(a: &dyn Release, current: LiveBlock) {
///     unsafe { a.release(current); a.release(current); }
/// }
/// ```
/// ```compile_fail,E0616
/// use allocx_core::LiveBlock;
/// fn extend(b: &mut LiveBlock) { b.granted = usize::MAX; }
/// ```
/// ```compile_fail,E0277
/// use allocx_core::LiveBlock;
/// fn send<T: Send>() {}
/// send::<LiveBlock>();
/// ```
#[must_use]
#[derive(Debug)]
pub struct LiveBlock {
    pointer: NonNull<u8>,
    request: AllocRequest,
    granted: usize,
}

/// Single-word owning token for fixed-layout slots with an independent layout witness.
/// Pointer views alone cannot be converted to tokens.
#[must_use]
#[derive(Debug)]
pub struct ExactBase(NonNull<u8>);

/// An exact record without a redundant length. This is not a separate
/// allocation protocol; retirement requires conversion back to [LiveBlock].
#[must_use]
#[derive(Debug)]
pub struct ExactStorage {
    base: ExactBase,
    request: AllocRequest,
}

impl AllocGoal {
    /// The ceiling is a byte count, not a second layout or a minimum.
    pub const fn try_new(request: AllocRequest, ceiling: usize) -> Result<Self, InvalidCeiling> {
        if ceiling < request.layout().size() || ceiling > isize::MAX as usize {
            return Err(InvalidCeiling);
        }
        Ok(Self { request, ceiling })
    }

    /// No access beyond the request.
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

impl LiveBlock {
    /// Creates a record for an endpoint that controls the complete region.
    ///
    /// # Safety
    /// Only a storage issuer or a verified ownership transformation may issue
    /// this record. The complete, exclusive allocation must satisfy C1–C11:
    /// `pointer` carries its original provenance for the entire granted prefix,
    /// including any permitted excess; it is aligned to the exact request.
    /// `goal.request().layout().size() <= granted <= goal.ceiling()`. No other
    /// receipt may remain usable. Never recreate a receipt from a pointer view.
    #[inline]
    pub const unsafe fn issue(pointer: NonNull<u8>, goal: AllocGoal, granted: usize) -> Self {
        Self {
            pointer,
            request: goal.request(),
            granted,
        }
    }

    /// Switches an exact record between two layouts at a common base.
    ///
    /// # Safety
    /// Only an endpoint with an immutable, reversible layout mapping may
    /// transform the unique current record. Both layouts must be exact,
    /// with valid alignment and provenance. Never truncate an extended
    /// grant. The inner owner is frozen while the outer record is in use;
    /// restore the outer record on precommit error or unwind.
    pub unsafe fn rebind_exact(&mut self, request: AllocRequest) {
        self.request = request;
        self.granted = request.layout().size();
    }

    /// Lossless encoding for an exact receipt. An extended grant is returned
    /// untouched, never shortened to manufacture an exact record.
    pub fn try_into_exact(self) -> Result<ExactStorage, Self> {
        if self.granted != self.request.layout().size() {
            return Err(self);
        }
        Ok(ExactStorage {
            base: ExactBase(self.pointer),
            request: self.request,
        })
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

impl ExactStorage {
    /// Original allocation base, not an owning token.
    pub const fn pointer(&self) -> NonNull<u8> {
        self.base.pointer()
    }

    /// The unique layout required for retirement.
    pub const fn request(&self) -> AllocRequest {
        self.request
    }

    /// Restores the full record without altering ownership or permissions.
    pub const fn into_live(self) -> LiveBlock {
        // SAFETY: The token and witness have never been separated.
        unsafe { self.base.into_live(self.request) }
    }

    /// Separates the owning token from its exact layout witness.
    pub const fn into_parts(self) -> (ExactBase, AllocRequest) {
        (self.base, self.request)
    }
}

impl ExactBase {
    /// A non-owning view of the allocation base.
    pub const fn pointer(&self) -> NonNull<u8> {
        self.0
    }

    /// Encodes a temporary tag without discarding provenance.
    ///
    /// # Safety
    /// This is a reversible encoding only. The caller must undo it before
    /// dereferencing, decoding, or transferring the token to an untagged owner.
    pub unsafe fn map_addr(self, f: impl FnOnce(NonZeroUsize) -> NonZeroUsize) -> Self {
        Self(self.0.map_addr(f))
    }

    /// Moves an exact token between an internal allocation and its unique
    /// payload, retaining provenance for the entire allocation.
    ///
    /// # Safety
    /// Both ends and all intervening bytes must lie in this single live
    /// allocation. Preserve a reversible layout and offset witness. The inner
    /// owner is frozen until the outer token is consumed and translated back.
    pub unsafe fn offset(self, bytes: isize) -> Self {
        // SAFETY: The complete displacement is within one live allocation.
        Self(unsafe { self.0.offset(bytes) })
    }

    /// Restores the complete record using its original layout witness.
    ///
    /// # Safety
    /// The request must be the exact witness originally paired with this token,
    /// or the corresponding exact payload layout in a proven reversible mapping.
    /// Its domain, generation, exclusivity and provenance must still be intact.
    pub const unsafe fn into_live(self, request: AllocRequest) -> LiveBlock {
        LiveBlock {
            pointer: self.0,
            request,
            granted: request.layout().size(),
        }
    }
}

/// Unique owner of raw, possibly uninitialized bytes.
///
/// ```compile_fail,E0499
/// use allocx_core::{OwnedBlock, Release, AllocGoal};
/// fn stale<A: Release>(b: &mut OwnedBlock<A>, goal: AllocGoal) {
///     let s = b.bytes_mut();
///     let _ = b.try_resize_prefix(goal, 0);
///     s[0].write(1);
/// }
/// ```
/// ```compile_fail,E0382
/// use allocx_core::{OwnedBlock, Release};
/// fn duplicate<A: Release>(b: OwnedBlock<A>) { drop(b); drop(b); }
/// ```
/// ```compile_fail,E0594
/// use allocx_core::{OwnedBlock, Release};
/// fn replace<A: Release>(b: &mut OwnedBlock<A>, a: A) { *b.allocator() = a; }
/// ```
/// ```compile_fail,E0599
/// use allocx_core::{Allocate, LiveBlock};
/// unsafe fn incomplete(a: &dyn Allocate, b: LiveBlock) { unsafe { a.release(b) }; }
/// ```
/// ```compile_fail,E0277
/// use allocx_core::{OwnedBlock, Release};
/// fn send<T:Send>() {}
/// fn missing_bound<A:Release>() {send::<OwnedBlock<A>>();}
/// ```
pub struct OwnedBlock<A: Release> {
    live: Option<LiveBlock>,
    allocator: A,
}

// SAFETY: Only the whole block moves, including the issuing endpoint.
// No typed values or borrowed views are sent by this byte-level owner.
unsafe impl<A: Release + Send> Send for OwnedBlock<A> {}

// SAFETY: Access to the payload requires exclusive access to the owner.
unsafe impl<A: Release + Sync> Sync for OwnedBlock<A> {}

impl<A: Release> OwnedBlock<A> {
    /// Returns the original handle as well as the failure on refusal.
    pub fn try_new_in(goal: AllocGoal, allocator: A) -> Result<Self, (AllocError, A)> {
        match allocator.try_allocate(goal) {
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
        goal: AllocGoal,
        keep_bytes: usize,
    ) -> Result<(), AllocError> {
        let current = self.live.as_mut().expect("live owner");
        let ranges = [ResizeRange {
            source_offset: 0,
            destination_offset: 0,
            len: keep_bytes,
        }];
        validate_resize_ranges(current, goal, &ranges)?;
        // SAFETY: No typed ownership or outstanding borrows; mapping checked.
        unsafe { self.allocator.try_resize(current, goal, &ranges) }
    }

    fn record(&self) -> &LiveBlock {
        self.live.as_ref().expect("live owner")
    }
}

impl<'a, A: Release + ?Sized> OwnedBlock<&'a A> {
    /// Allocates one exact block using a borrowed endpoint.
    pub fn try_new(allocator: &'a A, request: AllocRequest) -> Result<Self, AllocError> {
        Self::try_new_in(request.exact(), allocator).map_err(|(e, _)| e)
    }
}

impl<A: Release> OwnedBlock<A> {
    /// Transfers the endpoint and sole current release obligation to the caller.
    pub fn into_raw_parts(self) -> (A, LiveBlock) {
        let mut owner = ManuallyDrop::new(self);
        let live = owner.live.take().expect("live owner");
        // SAFETY: The complete handle is moved out once. ManuallyDrop prevents
        // both a second move and the ordinary release path.
        let allocator = unsafe { ptr::read(&owner.allocator) };
        (allocator, live)
    }
}

impl<A: Release> Drop for OwnedBlock<A> {
    fn drop(&mut self) {
        if let Some(current) = self.live.take() {
            // SAFETY: The record is consumed once, before the endpoint drops.
            unsafe { self.allocator.release(current) };
        }
    }
}
