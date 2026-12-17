//! The receipt format is internal. The mode, not the byte count, selects
//! issuance, replacement and retirement. Neither an enum tag nor an extra
//! word is needed on the ordinary path: the existing capacity word stores
//! bytes instead of elements.

use core::{alloc::Layout, marker::PhantomData, mem::size_of, ptr::NonNull};

use crate::{
    AllocError, AllocRequest, Release, ReserveError, ResizeRange,
    grant::{GrantEndpoint, GrantGoal, RawGrant},
};

/// Ordinary exact-request storage, including for grant-capable endpoints.
pub enum Exact {}

/// Storage issued and returned exclusively through the grant protocol.
pub enum Granted {}

/// Internal receipt. This module is private and the fields are never exported.
pub struct Receipt {
    pointer: NonNull<u8>,
    request: AllocRequest,
    bytes: usize,
}

impl Receipt {
    fn from_grant(record: RawGrant) -> Self {
        Self {
            pointer: record.pointer(),
            request: record.request(),
            bytes: record.granted_len(),
        }
    }

    unsafe fn grant(&self) -> RawGrant {
        // SAFETY: Granted is the only mode calling this. Transfer of the
        // complete receipt, never expansion of an ordinary block or reborrow.
        unsafe { RawGrant::from_raw_parts(self.pointer, self.request, self.bytes) }
    }
}

/// Sealed transport: no downstream safe code can implement a storage mode.
pub trait Protocol<A: Release> {
    unsafe fn allocate(a: &A, goal: GrantGoal) -> Result<Receipt, AllocError>;

    unsafe fn resize(
        a: &A,
        old: &mut Receipt,
        goal: GrantGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError>;

    unsafe fn release(a: &A, old: Receipt);
}

/// Closed choice of storage protocol for an initialized prefix.
pub trait Mode<A: Release>: Protocol<A> {}

impl<A: Release> Protocol<A> for Exact {
    unsafe fn allocate(a: &A, goal: GrantGoal) -> Result<Receipt, AllocError> {
        let request = goal.request();
        let pointer = a.try_allocate(request)?;
        Ok(Receipt {
            pointer,
            request,
            bytes: request.layout().size(),
        })
    }

    unsafe fn resize(
        a: &A,
        old: &mut Receipt,
        goal: GrantGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        let request = goal.request();
        // SAFETY: Exact receipts carry their original request, and the
        // prefix is the only owner of the complete mapped values.
        let pointer = unsafe { a.try_resize(old.pointer, old.request, request, ranges)? };
        *old = Receipt {
            pointer,
            request,
            bytes: request.layout().size(),
        };
        Ok(())
    }

    unsafe fn release(a: &A, old: Receipt) {
        // SAFETY: A matching Exact block, with no remaining live values.
        unsafe { a.release(old.pointer, old.request) };
    }
}

impl<A: Release> Mode<A> for Exact {}

impl<A: GrantEndpoint> Protocol<A> for Granted {
    unsafe fn allocate(a: &A, goal: GrantGoal) -> Result<Receipt, AllocError> {
        // SAFETY: Immediately move the unique grant into its intact receipt.
        unsafe { a.try_allocate_grant(goal) }.map(Receipt::from_grant)
    }

    unsafe fn resize(
        a: &A,
        old: &mut Receipt,
        goal: GrantGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        // SAFETY: Temporarily transfer this one live grant to the call.
        // Refusal/unwind leaves the original receipt intact. Success replaces
        // it without any intervening fallible operation or callback.
        let mut current = unsafe { old.grant() };
        // SAFETY: Checked mapping of the entire live prefix, no other accesses.
        unsafe { a.try_resize_grant(&mut current, goal, ranges)? };
        *old = Receipt::from_grant(current);
        Ok(())
    }

    unsafe fn release(a: &A, old: Receipt) {
        // SAFETY: Only Granted can reach this path. Consume the sole receipt.
        unsafe { a.release_grant(old.grant()) };
    }
}

impl<A: GrantEndpoint> Mode<A> for Granted {}

pub(super) struct Storage<T, A: Release, M: Mode<A>> {
    live: Option<Receipt>,
    allocator: A,
    marker: PhantomData<(T, M)>,
}

// SAFETY: The original endpoint and every live value move with this record.
// Both sealed modes carry no thread-affine state.
unsafe impl<T: Send, A: Release + Send, M: Mode<A>> Send for Storage<T, A, M> {}

// SAFETY: Shared views can only borrow the endpoint and initialized elements.
unsafe impl<T: Sync, A: Release + Sync, M: Mode<A>> Sync for Storage<T, A, M> {}

impl<T, A: Release, M: Mode<A>> Storage<T, A, M> {
    pub(super) fn new(allocator: A) -> Self {
        Self {
            live: None,
            allocator,
            marker: PhantomData,
        }
    }

    fn goal(capacity: usize, ceiling: Option<usize>) -> Result<GrantGoal, ReserveError> {
        let layout = Layout::array::<T>(capacity).map_err(|_| ReserveError::CapacityOverflow)?;
        let request = AllocRequest::try_new(layout).map_err(|_| ReserveError::CapacityOverflow)?;
        GrantGoal::try_new(request, ceiling.unwrap_or(layout.size()))
            .map_err(|_| ReserveError::CapacityOverflow)
    }

    pub(super) fn try_with_capacity_recovering_allocator(
        capacity: usize,
        allocator: A,
    ) -> Result<Self, (ReserveError, A)> {
        if capacity == 0 || size_of::<T>() == 0 {
            return Ok(Self::new(allocator));
        }
        let goal = match Self::goal(capacity, Some(isize::MAX as usize)) {
            Ok(goal) => goal,
            Err(e) => return Err((e, allocator)),
        };
        // SAFETY: Immediately put the receipt beside its issuing handle.
        match unsafe { M::allocate(&allocator, goal) } {
            Ok(live) => Ok(Self {
                live: Some(live),
                allocator,
                marker: PhantomData,
            }),
            Err(e) => Err((e.into(), allocator)),
        }
    }

    pub(super) const fn capacity(&self) -> usize {
        if size_of::<T>() == 0 {
            usize::MAX
        } else {
            self.granted_len() / size_of::<T>()
        }
    }

    pub(super) const fn granted_len(&self) -> usize {
        match &self.live {
            Some(record) => record.bytes,
            None => 0,
        }
    }

    pub(super) const fn request(&self) -> Option<AllocRequest> {
        match &self.live {
            Some(record) => Some(record.request),
            None => None,
        }
    }

    pub(super) const fn allocator(&self) -> &A {
        &self.allocator
    }

    pub(super) fn as_ptr(&self) -> *const T {
        self.base().as_ptr()
    }

    pub(super) fn as_mut_ptr(&mut self) -> *mut T {
        self.base().as_ptr()
    }

    fn base(&self) -> NonNull<T> {
        match &self.live {
            Some(record) => record.pointer.cast(),
            None => NonNull::dangling(),
        }
    }

    // The caller owns exactly 0..initialized, with no outstanding borrows.
    pub(super) unsafe fn try_set_capacity(
        &mut self,
        capacity: usize,
        initialized: usize,
        ceiling: Option<usize>,
    ) -> Result<(), ReserveError> {
        if capacity < initialized || initialized > self.capacity() {
            return Err(ReserveError::CapacityOverflow);
        }
        if size_of::<T>() == 0 {
            return Ok(());
        }
        if capacity == 0 {
            self.retire();
            return Ok(());
        }
        let goal = Self::goal(capacity, ceiling)?;
        match &mut self.live {
            None => {
                // SAFETY: The receipt and handle remain together in this storage.
                self.live = Some(unsafe { M::allocate(&self.allocator, goal)? });
            }
            Some(old) => {
                if old.request == goal.request() && old.bytes <= goal.ceiling() {
                    return Ok(());
                }
                let len = initialized
                    .checked_mul(size_of::<T>())
                    .ok_or(ReserveError::CapacityOverflow)?;
                let ranges = [ResizeRange {
                    source_offset: 0,
                    destination_offset: 0,
                    len,
                }];
                // SAFETY: All live elements fit the new request and the old
                // authorized range, even when len exceeds the old request.
                unsafe { M::resize(&self.allocator, old, goal, &ranges)? };
            }
        }
        Ok(())
    }

    fn retire(&mut self) {
        if let Some(old) = self.live.take() {
            // SAFETY: Value owners retire their ranges before storage is
            // returned (remaining values may leak if a destructor unwinds).
            unsafe { M::release(&self.allocator, old) };
        }
    }
}

impl<T, A: Release, M: Mode<A>> Drop for Storage<T, A, M> {
    fn drop(&mut self) {
        self.retire();
    }
}
