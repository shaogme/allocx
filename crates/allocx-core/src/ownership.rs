//! Allocation ownership and typed raw-storage helpers.

use core::{alloc::Layout, marker::PhantomData, mem::size_of, ptr::NonNull};

use crate::{AllocRequest, LiveBlock, OwnedBlock, Release, ReserveError, ResizeRange};

/// A raw storage owner using a borrowed endpoint.
pub type BlockGuard<'a, A> = OwnedBlock<&'a A>;

fn request_for<T>(capacity: usize) -> Result<AllocRequest, ReserveError> {
    let layout = Layout::array::<T>(capacity).map_err(|_| ReserveError::CapacityOverflow)?;
    AllocRequest::try_new(layout).map_err(|_| ReserveError::CapacityOverflow)
}

/// Owns typed storage and its allocator handle without tracking or dropping initialized `T` values.
///
/// The buffer retains the exact byte request associated with each non-empty allocation. Its raw
/// pointers do not grant permission to read, write, or create references; callers must maintain
/// initialized ranges and collection invariants themselves. Dropping the buffer releases its
/// backing block once but never drops values of `T`.
pub struct RawBuffer<T, A: Release> {
    live: Option<LiveBlock>,
    marker: PhantomData<T>,
    allocator: A,
}

// SAFETY: Moving a buffer moves its allocation pointer and allocator handle together, preserving
// the allocation domain. Any initialized values in its slots may cross threads only when `T: Send`.
unsafe impl<T: Send, A: Release + Send> Send for RawBuffer<T, A> {}

// SAFETY: Shared access exposes the allocator by shared reference and the backing pointer as
// read-only; `A: Sync` and `T: Sync` preserve those shared-access guarantees.
unsafe impl<T: Sync, A: Release + Sync> Sync for RawBuffer<T, A> {}

impl<T, A: Release> RawBuffer<T, A> {
    /// Creates an empty raw buffer that owns the allocator handle.
    ///
    /// For a zero-sized `T`, the logical capacity is `usize::MAX` and no allocation is requested.
    pub fn new(allocator: A) -> Self {
        Self {
            live: None,
            marker: PhantomData,
            allocator,
        }
    }

    /// Allocates storage for `capacity` elements while retaining the exact block request.
    pub fn try_with_capacity(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_recovering_allocator(capacity, allocator)
            .map_err(|(error, _allocator)| error)
    }

    /// Allocates storage and returns the allocator handle if the request fails.
    ///
    /// A zero capacity or zero-sized `T` succeeds without calling the allocator. Layout overflow
    /// is returned as `ReserveError::CapacityOverflow`; allocation failure is returned as
    /// `ReserveError::Alloc` with the original handle.
    pub fn try_with_capacity_recovering_allocator(
        capacity: usize,
        allocator: A,
    ) -> Result<Self, (ReserveError, A)> {
        if size_of::<T>() == 0 || capacity == 0 {
            return Ok(Self::new(allocator));
        }
        let request = match request_for::<T>(capacity) {
            Ok(request) => request,
            Err(error) => return Err((error, allocator)),
        };
        let live = match allocator.try_allocate(request.exact()) {
            Ok(live) => live,
            Err(error) => return Err((ReserveError::Alloc(error), allocator)),
        };
        Ok(Self {
            live: Some(live),
            marker: PhantomData,
            allocator,
        })
    }

    /// Returns the number of elements this buffer can hold without another allocation.
    pub const fn capacity(&self) -> usize {
        if size_of::<T>() == 0 {
            return usize::MAX;
        }
        match &self.live {
            Some(live) => live.granted_len() / size_of::<T>(),
            None => 0,
        }
    }

    const fn base(&self) -> NonNull<T> {
        match &self.live {
            Some(live) => live.pointer().cast(),
            None => NonNull::dangling(),
        }
    }

    /// Returns a pointer to the beginning of the backing storage.
    pub const fn as_ptr(&self) -> *const T {
        self.base().as_ptr()
    }

    /// Returns a mutable pointer to the beginning of the backing storage.
    pub const fn as_mut_ptr(&mut self) -> *mut T {
        self.base().as_ptr()
    }

    /// Returns the allocator handle that owns this buffer's allocation domain.
    pub const fn allocator(&self) -> &A {
        &self.allocator
    }

    /// Changes capacity, moving the complete initialized prefix without dropping its values.
    ///
    /// When `new_capacity` equals the current capacity, this is a no-op. A count larger than the
    /// current capacity or a new capacity smaller than `initialized` returns
    /// `ReserveError::CapacityOverflow`. Existing non-empty blocks use the allocator's unified
    /// resize operation. Any error preserves the pointer, capacity, request, and initialized
    /// values. A new zero capacity is valid only when `initialized` is zero and releases the old
    /// block.
    ///
    /// # Safety
    /// `initialized` must be at most the current capacity and identify every initialized value in
    /// this buffer as the prefix `0..initialized`; each value must be uniquely owned by the
    /// caller. No other slot may contain a live value. The caller must not access these values or
    /// the backing storage during the operation. The buffer must remain the sole owner of its
    /// allocation, and its allocator must remain valid for the call (C1–C7, C10–C11). For a
    /// zero-sized `T`, the count describes logical values rather than distinct addresses.
    pub unsafe fn try_set_capacity(
        &mut self,
        new_capacity: usize,
        initialized: usize,
    ) -> Result<(), ReserveError> {
        if initialized > self.capacity() || new_capacity < initialized {
            return Err(ReserveError::CapacityOverflow);
        }
        if size_of::<T>() == 0 || new_capacity == self.capacity() {
            return Ok(());
        }
        if new_capacity == 0 {
            self.retire();
            return Ok(());
        }
        let next = request_for::<T>(new_capacity)?.exact();
        if self.live.is_none() {
            self.live = Some(self.allocator.try_allocate(next)?);
            return Ok(());
        }
        let initialized_bytes = initialized
            .checked_mul(size_of::<T>())
            .ok_or(ReserveError::CapacityOverflow)?;
        let ranges = [ResizeRange {
            source_offset: 0,
            destination_offset: 0,
            len: initialized_bytes,
        }];
        // SAFETY: The range maps the full initialized prefix, whose values are uniquely owned and
        // inaccessible for the duration of this call. The typed array layouts provide alignment.
        unsafe {
            self.allocator
                .try_resize(self.live.as_mut().expect("live storage"), next, &ranges)?
        };
        Ok(())
    }

    /// Changes capacity while moving a complete initialized circular range into logical order.
    ///
    /// When `new_capacity` equals the current capacity, this is a no-op and does not linearize the
    /// range. An invalid count, capacity, or head returns `ReserveError::CapacityOverflow`. Any
    /// error preserves the pointer, capacity, request, and initialized values. A new zero capacity
    /// is valid only when `initialized` is zero and releases the old block.
    ///
    /// # Safety
    /// `initialized` must be at most the current capacity and identify every initialized value in
    /// the buffer as the circular range of `initialized` slots beginning at `head`; each value
    /// must be uniquely owned by the caller, and no other slot may contain a live value. For an
    /// empty buffer, `head` must be zero. For a non-empty buffer, `head` must be below the current
    /// capacity. The caller must not access the values or backing storage during the operation.
    /// The buffer must remain the sole owner of its allocation, and its allocator must remain
    /// valid for the call (C1–C7, C10–C11). For a zero-sized `T`, the count describes logical
    /// values rather than distinct addresses.
    pub unsafe fn try_set_capacity_circular(
        &mut self,
        new_capacity: usize,
        initialized: usize,
        head: usize,
    ) -> Result<(), ReserveError> {
        if initialized > self.capacity()
            || new_capacity < initialized
            || (self.capacity() == 0 && head != 0)
            || (self.capacity() > 0 && head >= self.capacity())
        {
            return Err(ReserveError::CapacityOverflow);
        }
        if size_of::<T>() == 0 || new_capacity == self.capacity() {
            return Ok(());
        }
        if new_capacity == 0 {
            self.retire();
            return Ok(());
        }
        let next = request_for::<T>(new_capacity)?.exact();
        if self.live.is_none() {
            self.live = Some(self.allocator.try_allocate(next)?);
            return Ok(());
        }
        let first_len = initialized.min(self.capacity() - head);
        let second_len = initialized - first_len;
        let element_size = size_of::<T>();
        let first_source_offset = head
            .checked_mul(element_size)
            .ok_or(ReserveError::CapacityOverflow)?;
        let first_bytes = first_len
            .checked_mul(element_size)
            .ok_or(ReserveError::CapacityOverflow)?;
        let second_bytes = second_len
            .checked_mul(element_size)
            .ok_or(ReserveError::CapacityOverflow)?;
        let ranges = [
            ResizeRange {
                source_offset: first_source_offset,
                destination_offset: 0,
                len: first_bytes,
            },
            ResizeRange {
                source_offset: 0,
                destination_offset: first_bytes,
                len: second_bytes,
            },
        ];
        // SAFETY: These disjoint ranges map every initialized circular value into logical order;
        // the typed array layouts preserve alignment and the caller holds unique ownership.
        unsafe {
            self.allocator
                .try_resize(self.live.as_mut().expect("live storage"), next, &ranges)?
        };
        Ok(())
    }
}

impl<T, A: Release> RawBuffer<T, A> {
    fn retire(&mut self) {
        if let Some(current) = self.live.take() {
            // SAFETY: The unique owner is being retired with its endpoint.
            unsafe { self.allocator.release(current) };
        }
    }
}

impl<T, A: Release> Drop for RawBuffer<T, A> {
    fn drop(&mut self) {
        self.retire();
    }
}
