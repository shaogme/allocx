//! Opt-in capacity is a property of a live owner, never of an address.

use core::{
    mem::{ManuallyDrop, MaybeUninit, align_of, offset_of, size_of},
    num::NonZeroUsize,
    ptr::{self, NonNull},
    slice,
};

use crate::{AllocError, AllocRequest, Allocate, Release, ResizeRange, validate_resize_ranges};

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
#[repr(C)]
pub struct LiveBlock {
    request: AllocRequest,
    pointer: NonNull<u8>,
    granted: usize,
}

/// Reusable storage for one unique [LiveBlock], vacant until the base is published.
///
/// Vacant fields have no meaning. Failure and precommit unwind leave the same
/// slot vacant, so the caller can retry. A live slot may be moved like a record;
/// obtaining a pointer or a borrowed record never creates another owner. As
/// with a standalone record, dropping a raw slot does not retire its block.
/// Use [OwnedBlock] when automatic retirement is needed.
///
/// ```compile_fail,E0382
/// use allocx_core::LiveSlot;
/// let slot = LiveSlot::new();
/// drop(slot);
/// drop(slot);
/// ```
#[must_use]
#[repr(C)]
pub struct LiveSlot {
    request: MaybeUninit<AllocRequest>,
    pointer: Option<NonNull<u8>>,
    granted: usize,
}

/// Staged fields of a still-vacant slot. Only the issuing endpoint may publish.
///
/// Dropping this handle does not install a record or roll back backend state;
/// the endpoint remains responsible for releasing any uncommitted storage.
#[must_use]
pub struct SlotPublication<'a> {
    slot: &'a mut LiveSlot,
}

const _: () = {
    assert!(size_of::<LiveSlot>() == size_of::<LiveBlock>());
    assert!(align_of::<LiveSlot>() == align_of::<LiveBlock>());
    assert!(offset_of!(LiveSlot, request) == offset_of!(LiveBlock, request));
    assert!(offset_of!(LiveSlot, pointer) == offset_of!(LiveBlock, pointer));
    assert!(offset_of!(LiveSlot, granted) == offset_of!(LiveBlock, granted));
};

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

    /// Splits a validated goal into the register-sized pieces of the slot ABI.
    /// Absence of a ceiling means exact; it never means unbounded.
    #[inline]
    pub const fn slot_args(self) -> (AllocRequest, Option<NonZeroUsize>) {
        let ceiling = if self.ceiling == self.request.layout().size() {
            None
        } else {
            NonZeroUsize::new(self.ceiling)
        };
        (self.request, ceiling)
    }

    /// Restores the goal in an implementation of the slot entry point.
    ///
    /// # Safety
    /// These are the components of a valid goal: a present ceiling is at least
    /// the request length and at most isize::MAX. Absence means exact.
    #[inline]
    pub const unsafe fn from_slot_args(
        request: AllocRequest,
        ceiling: Option<NonZeroUsize>,
    ) -> Self {
        Self {
            request,
            ceiling: match ceiling {
                Some(ceiling) => ceiling.get(),
                None => request.layout().size(),
            },
        }
    }
}

impl LiveSlot {
    /// Makes an empty slot without initializing a request or allocating storage.
    #[inline]
    pub const fn new() -> Self {
        Self {
            request: MaybeUninit::uninit(),
            pointer: None,
            granted: 0,
        }
    }

    /// Encodes the same unique live record in slot storage.
    #[inline]
    pub const fn from_record(record: LiveBlock) -> Self {
        Self {
            request: MaybeUninit::new(record.request),
            pointer: Some(record.pointer),
            granted: record.granted,
        }
    }

    /// Tests whether a new record may be issued into this slot.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.pointer.is_none()
    }

    /// A raw view of the base, not a separate release obligation.
    #[inline]
    pub const fn pointer(&self) -> Option<NonNull<u8>> {
        self.pointer
    }

    /// Borrows the currently live record without copying it.
    #[inline]
    pub const fn as_record(&self) -> Option<&LiveBlock> {
        if self.is_empty() {
            None
        } else {
            // SAFETY: A non-null publication proves all fields are valid.
            // Both C layouts coincide; the unique release right stays here.
            Some(unsafe { &*(self as *const Self).cast::<LiveBlock>() })
        }
    }

    /// Exclusively borrows the current record, e.g. for transactional resize.
    /// A replacement record carries its own issuing domain.
    #[inline]
    pub fn as_record_mut(&mut self) -> Option<&mut LiveBlock> {
        if self.is_empty() {
            None
        } else {
            // SAFETY: The layouts and validity agree in the live state;
            // LiveBlock cannot be emptied or overwritten except with another
            // valid record. The exclusive borrow precludes publication.
            Some(unsafe { &mut *(self as *mut Self).cast::<LiveBlock>() })
        }
    }

    /// Removes the unique record, leaving this storage vacant.
    #[inline]
    pub fn take(&mut self) -> Option<LiveBlock> {
        let pointer = self.pointer.take()?;
        // SAFETY: Only a valid record could have installed a non-null pointer.
        let request = unsafe { self.request.assume_init_read() };
        Some(LiveBlock {
            request,
            pointer,
            granted: self.granted,
        })
    }

    /// Issues into an empty slot, checking the empty state before dispatch.
    ///
    /// Returns CorruptState without calling the endpoint if this slot already
    /// holds a record. Refusal does not disturb any prior allocation or routing.
    #[inline]
    pub fn try_allocate_with<A: Allocate + ?Sized>(
        &mut self,
        allocator: &A,
        goal: AllocGoal,
    ) -> Result<(), AllocError> {
        if !self.is_empty() {
            return Err(AllocError::corrupt_state());
        }
        let (request, ceiling) = goal.slot_args();
        // SAFETY: The slot is empty and the source goal already validated.
        unsafe { allocator.try_allocate_into(request, ceiling, self) }
    }

    /// Stages the layout and length of an uncommitted record, leaving it vacant.
    ///
    /// # Safety
    /// This slot must be empty. Supply the exact request and a grant authorized
    /// by the original goal and the endpoint, to be backed by the eventual
    /// publication. Never use an initialized length as the grant.
    #[inline(always)]
    pub unsafe fn prepare(&mut self, request: AllocRequest, granted: usize) -> SlotPublication<'_> {
        self.request.write(request);
        self.granted = granted;
        SlotPublication { slot: self }
    }

    /// Clears the live pointer in place, then retires the exact request.
    ///
    /// # Safety
    /// This is the complete, uniquely owned live record from the endpoint
    /// performing retirement. No values or accessible borrows may remain.
    /// The callback must retire the original storage exactly once under C5,
    /// without allocating or unwinding. It is not a pointer-only release API.
    #[inline(always)]
    pub unsafe fn retire_with(&mut self, retire: impl FnOnce(NonNull<u8>, AllocRequest)) {
        // SAFETY: The live state proves initialized metadata and a non-null
        // pointer. Take only that pointer, not a copy from a borrowed owner.
        let request = unsafe { self.request.assume_init_read() };
        let pointer = unsafe { self.pointer.take().unwrap_unchecked() };
        retire(pointer, request);
    }
}

impl Default for LiveSlot {
    fn default() -> Self {
        Self::new()
    }
}

impl SlotPublication<'_> {
    /// Publishes the proven live allocation as the final, infallible write.
    ///
    /// # Safety
    /// The pointer carries exclusive, aligned provenance for the entire
    /// staged grant from the issuing domain, with no other live record.
    /// Publication commits the allocation under C1–C11. The endpoint must
    /// have completed all fallible work and cannot unwind afterward.
    #[inline(always)]
    pub unsafe fn publish(self, pointer: NonNull<u8>) {
        self.slot.pointer = Some(pointer);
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
    live: LiveSlot,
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
        let mut live = LiveSlot::new();
        let (request, ceiling) = goal.slot_args();
        // SAFETY: The new slot is vacant and the goal was validated.
        match unsafe { allocator.try_allocate_into(request, ceiling, &mut live) } {
            Ok(()) => Ok(Self { live, allocator }),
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
        let current = self.live.as_record_mut().expect("live owner");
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
        self.live.as_record().expect("live owner")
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
        // SAFETY: A constructed owner always holds one live allocation,
        // except when into_raw_parts bypasses Drop. The endpoint is unchanged.
        unsafe { self.allocator.release_from(&mut self.live) };
    }
}
