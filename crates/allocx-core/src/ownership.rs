//! Allocation ownership and typed raw-storage helpers.

use core::{
    alloc::Layout,
    marker::PhantomData,
    mem::{ManuallyDrop, size_of},
    ptr::{NonNull, read},
};

use crate::{
    AllocGoal, AllocRequest, ExactOnly, LiveSlot, OwnedBlock, Release, ReserveError, ResizeRange,
    typed::GrantPolicy,
};

/// A raw storage owner using a borrowed endpoint.
pub type BlockGuard<'a, A> = OwnedBlock<&'a A>;

/// Owns typed storage and its issuing handle. Never tracks or drops values of `T`.
///
/// Exact constructors remain exact even if this endpoint can grant excess. Explicit grant
/// operations retain the original byte request and the *actual* byte authorization in one slot.
/// Raw pointers are borrowed views, not release tokens or initialized-value witnesses.
pub struct RawBuffer<T, A: Release> {
    live: LiveSlot,
    marker: PhantomData<T>,
    allocator: A,
}

// SAFETY: The endpoint and unique receipt move with all live slots of T.
unsafe impl<T: Send, A: Release + Send> Send for RawBuffer<T, A> {}

// SAFETY: Shared access does not permit mutation or resize of the backing storage.
unsafe impl<T: Sync, A: Release + Sync> Sync for RawBuffer<T, A> {}

impl<T, A: Release> RawBuffer<T, A> {
    /// A ZST has logical capacity usize::MAX and never requests a byte.
    pub const fn new(allocator: A) -> Self {
        Self {
            live: LiveSlot::new(),
            marker: PhantomData,
            allocator,
        }
    }

    fn goal(capacity: usize, grant: GrantPolicy) -> Result<AllocGoal, ReserveError> {
        let layout = Layout::array::<T>(capacity).map_err(|_| ReserveError::CapacityOverflow)?;
        let request = AllocRequest::try_new(layout).map_err(|_| ReserveError::CapacityOverflow)?;
        grant.goal(request)
    }

    /// Requests and authorizes exactly `capacity` slots.
    pub fn try_with_capacity(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_and_grant(capacity, allocator, GrantPolicy::Exact)
    }

    /// Requests and authorizes exactly `capacity` slots, recovering the issuer on failure.
    pub fn try_with_capacity_recovering_allocator(
        capacity: usize,
        allocator: A,
    ) -> Result<Self, (ReserveError, A)> {
        Self::try_with_grant_recovering(capacity, allocator, GrantPolicy::Exact)
    }

    /// Applies a ceiling only to this issuance; the returned grant need not reach it.
    #[inline]
    pub fn try_with_capacity_and_grant(
        capacity: usize,
        allocator: A,
        grant: GrantPolicy,
    ) -> Result<Self, ReserveError> {
        Self::try_with_grant_recovering(capacity, allocator, grant).map_err(|(e, _)| e)
    }

    #[inline]
    pub(super) fn try_with_grant_recovering(
        capacity: usize,
        allocator: A,
        grant: GrantPolicy,
    ) -> Result<Self, (ReserveError, A)> {
        if size_of::<T>() == 0 || capacity == 0 {
            return Ok(Self::new(allocator));
        }
        let mut live = LiveSlot::new();
        match Self::goal(capacity, grant).and_then(|goal| {
            live.try_allocate_with(&allocator, goal)
                .map_err(ReserveError::from)
        }) {
            Ok(()) => Ok(Self {
                live,
                marker: PhantomData,
                allocator,
            }),
            Err(error) => Err((error, allocator)),
        }
    }

    /// The current complete request, including alignment; vacant slots do not hold a request.
    pub const fn allocation_request(&self) -> Option<AllocRequest> {
        match self.live.as_record() {
            Some(live) => Some(live.request()),
            None => None,
        }
    }

    /// Number of requested bytes; zero also for logical ZST slots.
    pub const fn requested_bytes(&self) -> usize {
        match self.allocation_request() {
            Some(request) => request.layout().size(),
            None => 0,
        }
    }

    /// Element count in the actual request, never inferred from an absent block.
    pub const fn requested_capacity(&self) -> usize {
        match self.allocation_request() {
            Some(request) => request.layout().size() / size_of::<T>(),
            None => 0,
        }
    }

    /// Accessible bytes in the current record, including any partial trailing element.
    pub const fn granted_bytes(&self) -> usize {
        match self.live.as_record() {
            Some(live) => live.granted_len(),
            None => 0,
        }
    }

    /// Complete usable slots, or usize::MAX logical slots for a ZST.
    #[inline(always)]
    pub const fn capacity(&self) -> usize {
        if size_of::<T>() == 0 {
            usize::MAX
        } else {
            self.granted_bytes() / size_of::<T>()
        }
    }

    /// Resolving the immutable ticket once ties the bounds check directly to its writable base.
    #[inline(always)]
    pub(super) fn append_base(&mut self, initialized: usize) -> Option<NonNull<T>> {
        if size_of::<T>() == 0 {
            return (initialized < usize::MAX).then(NonNull::dangling);
        }
        let live = self.live.as_record()?;
        (initialized < live.granted_len() / size_of::<T>()).then(|| live.pointer().cast())
    }

    #[inline(always)]
    const fn base(&self) -> NonNull<T> {
        match self.live.pointer() {
            Some(pointer) => pointer.cast(),
            None => NonNull::dangling(),
        }
    }

    /// Returns a nonowning pointer to the backing storage.
    pub const fn as_ptr(&self) -> *const T {
        self.base().as_ptr()
    }

    /// Returns a nonowning pointer to the backing storage.
    pub const fn as_mut_ptr(&mut self) -> *mut T {
        self.base().as_ptr()
    }

    /// The issuing handle cannot be exchanged independently of its live slot.
    pub const fn allocator(&self) -> &A {
        &self.allocator
    }

    /// Changes both the requested and authorized capacity to `new_capacity`.
    ///
    /// # Safety
    /// Same requirements as [Self::try_set_capacity_with]: all live elements form the named
    /// uniquely owned prefix and there are no outstanding storage borrows.
    pub unsafe fn try_set_capacity(
        &mut self,
        new_capacity: usize,
        initialized: usize,
    ) -> Result<(), ReserveError> {
        // SAFETY: Identical prefix and ownership; only exact authorization is requested.
        unsafe { self.try_set_capacity_with(new_capacity, initialized, GrantPolicy::Exact) }
    }

    /// Requests a new layout with an explicit ceiling, preserving every complete live value.
    /// A refusal preserves the previous generation. Zero retires an empty allocation.
    ///
    /// # Safety
    /// The caller owns exactly `0..initialized`, including any live values beyond the old
    /// requested count. No other slot is live or borrowed. On success acquire new views from
    /// this owner, even when the allocator preserved the address.
    pub unsafe fn try_set_capacity_with(
        &mut self,
        new_capacity: usize,
        initialized: usize,
        grant: GrantPolicy,
    ) -> Result<(), ReserveError> {
        if initialized > self.capacity() || initialized > new_capacity {
            return Err(ReserveError::CapacityOverflow);
        }
        if size_of::<T>() == 0 {
            return Ok(());
        }
        if new_capacity == 0 {
            self.retire();
            return Ok(());
        }
        let next = Self::goal(new_capacity, grant)?;
        let ranges = [ResizeRange {
            source_offset: 0,
            destination_offset: 0,
            // Validated old capacity and new request both fit isize::MAX.
            len: initialized * size_of::<T>(),
        }];
        // SAFETY: The complete live prefix fits the new minimum, retaining offsets and alignment.
        unsafe { self.replace(next, &ranges, true) }
    }

    /// Changes exact capacity, linearizing a circular range when a resize is necessary.
    /// An already exact block of the requested size does not change its shape.
    ///
    /// # Safety
    /// Same uniquely owned circular range and borrowing obligations as [Self::try_set_capacity_circular_with].
    pub unsafe fn try_set_capacity_circular(
        &mut self,
        new_capacity: usize,
        initialized: usize,
        head: usize,
    ) -> Result<(), ReserveError> {
        self.check_ring(new_capacity, initialized, head)?;
        if new_capacity == self.requested_capacity()
            && self.requested_bytes() == self.granted_bytes()
        {
            return Ok(());
        }
        // SAFETY: Same range and owner, requesting exact storage.
        unsafe {
            self.try_set_capacity_circular_with(new_capacity, initialized, head, GrantPolicy::Exact)
        }
    }

    fn check_ring(
        &self,
        new_capacity: usize,
        initialized: usize,
        head: usize,
    ) -> Result<(), ReserveError> {
        if initialized > self.capacity()
            || initialized > new_capacity
            || (head != 0 && head >= self.capacity())
        {
            return Err(ReserveError::CapacityOverflow);
        }
        Ok(())
    }

    /// Linearizes the complete circular range into the new minimum; even an unchanged layout
    /// must re-map a nonempty nonzero head. The resulting usable capacity comes from its grant.
    ///
    /// # Safety
    /// Exactly `initialized` uniquely owned values start at `head` modulo the old usable
    /// capacity; no storage is borrowed or concurrently accessible. Only the newly issued
    /// record authorizes later accesses. ZSTs transfer logical positions without moving bytes.
    pub unsafe fn try_set_capacity_circular_with(
        &mut self,
        new_capacity: usize,
        initialized: usize,
        head: usize,
        grant: GrantPolicy,
    ) -> Result<(), ReserveError> {
        self.check_ring(new_capacity, initialized, head)?;
        if size_of::<T>() == 0 {
            return Ok(());
        }
        if new_capacity == 0 {
            self.retire();
            return Ok(());
        }
        let next = Self::goal(new_capacity, grant)?;
        let first_len = initialized.min(self.capacity() - head);
        let s = size_of::<T>();
        // Both subranges are in the old grant and every destination fits the selected minimum.
        let ranges = [
            ResizeRange {
                source_offset: head * s,
                destination_offset: 0,
                len: first_len * s,
            },
            ResizeRange {
                source_offset: 0,
                destination_offset: first_len * s,
                len: (initialized - first_len) * s,
            },
        ];
        // SAFETY: The two disjoint ranges transfer complete values in logical order.
        unsafe { self.replace(next, &ranges, initialized == 0 || head == 0) }
    }

    unsafe fn replace(
        &mut self,
        next: AllocGoal,
        ranges: &[ResizeRange],
        identity: bool,
    ) -> Result<(), ReserveError> {
        if let Some(old) = self.live.as_record_mut() {
            if identity && old.request() == next.request() && old.granted_len() <= next.ceiling() {
                return Ok(());
            }
            // SAFETY: The caller computed complete source and destination mappings, with no live borrows.
            unsafe {
                self.allocator.try_resize(old, next, ranges)?;
            }
        } else {
            self.live.try_allocate_with(&self.allocator, next)?;
        }
        Ok(())
    }

    fn retire(&mut self) {
        if !self.live.is_empty() {
            // SAFETY: No outstanding value or borrow. Return the uniquely held original record in its slot.
            unsafe { self.allocator.release_from(&mut self.live) };
        }
    }

    fn into_parts(self) -> (A, LiveSlot) {
        let owner = ManuallyDrop::new(self);
        // SAFETY: Transfer both nontrivial fields exactly once, with no fallible operations.
        unsafe { (read(&owner.allocator), read(&owner.live)) }
    }

    pub(super) fn try_into_exact_only(self) -> Result<RawBuffer<T, ExactOnly<A>>, Self> {
        if self.requested_bytes() != self.granted_bytes() {
            return Err(self);
        }
        let (issuer, live) = self.into_parts();
        Ok(RawBuffer {
            allocator: ExactOnly::new(issuer),
            live,
            marker: PhantomData,
        })
    }
}

impl<T, A: Release> RawBuffer<T, ExactOnly<A>> {
    pub(super) fn into_unrestricted(self) -> RawBuffer<T, A> {
        let (issuer, live) = self.into_parts();
        RawBuffer {
            allocator: issuer.into_inner(),
            live,
            marker: PhantomData,
        }
    }
}

impl<T, A: Release> Drop for RawBuffer<T, A> {
    fn drop(&mut self) {
        self.retire();
    }
}
