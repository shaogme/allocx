//! Allocation ownership and typed raw-storage helpers.

use core::{alloc::Layout, marker::PhantomData, mem::size_of, ptr::NonNull};

use crate::contracts::{AllocError, AllocRequest, Release, ReserveError, ResizeRange};

/// Owns one exact allocation until it is released or transferred.
///
/// This guard carries no initialized-value information. It is suitable for byte blocks and
/// storage whose typed initialization is tracked by another owner. Dropping an armed guard
/// releases the block once; consuming it with `into_raw_parts` transfers that release obligation.
pub struct BlockGuard<'a, A: Release + ?Sized> {
    allocator: &'a A,
    pointer: NonNull<u8>,
    request: AllocRequest,
    armed: bool,
}

impl<'a, A: Release + ?Sized> BlockGuard<'a, A> {
    /// Allocates and guards one exact block in `allocator`'s domain.
    ///
    /// If allocation fails, no guard is returned and the allocator's failure contract leaves all
    /// existing live blocks valid.
    pub fn try_new(allocator: &'a A, request: AllocRequest) -> Result<Self, AllocError> {
        let pointer = allocator.try_allocate(request)?;
        Ok(Self {
            allocator,
            pointer,
            request,
            armed: true,
        })
    }

    /// Returns the guarded block pointer while the guard still owns it.
    pub const fn pointer(&self) -> NonNull<u8> {
        self.pointer
    }

    /// Returns the exact request associated with the guarded block.
    pub const fn request(&self) -> AllocRequest {
        self.request
    }

    /// Transfers the pointer and exact request to a new owner exactly once.
    pub fn into_raw_parts(mut self) -> (NonNull<u8>, AllocRequest) {
        self.armed = false;
        (self.pointer, self.request)
    }
}

impl<A: Release + ?Sized> Drop for BlockGuard<'_, A> {
    fn drop(&mut self) {
        if self.armed {
            // SAFETY: An armed guard uniquely owns this exact allocation until it is disarmed.
            unsafe { self.allocator.release(self.pointer, self.request) };
        }
    }
}

fn request_for<T>(capacity: usize) -> Result<AllocRequest, ReserveError> {
    let layout = Layout::array::<T>(capacity).map_err(|_| ReserveError::CapacityOverflow)?;
    AllocRequest::try_new(layout).map_err(|_| ReserveError::CapacityOverflow)
}

fn allocate_raw_parts<A: Release + ?Sized>(
    allocator: &A,
    request: AllocRequest,
) -> Result<(NonNull<u8>, AllocRequest), AllocError> {
    let guard = BlockGuard::try_new(allocator, request)?;
    Ok(guard.into_raw_parts())
}

/// Owns typed storage and its allocator handle without tracking or dropping initialized `T` values.
///
/// The buffer retains the exact byte request associated with each non-empty allocation. Its raw
/// pointers do not grant permission to read, write, or create references; callers must maintain
/// initialized ranges and collection invariants themselves. Dropping the buffer releases its
/// backing block once but never drops values of `T`.
pub struct RawBuffer<T, A: Release> {
    pointer: NonNull<T>,
    capacity: usize,
    request: Option<AllocRequest>,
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
            pointer: NonNull::dangling(),
            capacity: if size_of::<T>() == 0 { usize::MAX } else { 0 },
            request: None,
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
        let parts = match allocate_raw_parts(&allocator, request) {
            Ok(parts) => parts,
            Err(error) => return Err((ReserveError::Alloc(error), allocator)),
        };
        let (pointer, request) = parts;
        let typed_pointer = pointer.cast::<T>();
        Ok(Self {
            pointer: typed_pointer,
            capacity,
            request: Some(request),
            allocator,
        })
    }

    /// Returns the number of elements this buffer can hold without another allocation.
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Returns a pointer to the beginning of the backing storage.
    pub const fn as_ptr(&self) -> *const T {
        self.pointer.as_ptr()
    }

    /// Returns a mutable pointer to the beginning of the backing storage.
    pub const fn as_mut_ptr(&mut self) -> *mut T {
        self.pointer.as_ptr()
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
        if initialized > self.capacity || new_capacity < initialized {
            return Err(ReserveError::CapacityOverflow);
        }
        if size_of::<T>() == 0 || new_capacity == self.capacity {
            return Ok(());
        }
        if new_capacity == 0 {
            let Some(old_request) = self.request.take() else {
                return Err(ReserveError::Alloc(AllocError::corrupt_state()));
            };
            let old_pointer = self.pointer.cast::<u8>();
            self.pointer = NonNull::dangling();
            self.capacity = 0;
            // SAFETY: The buffer uniquely owns the exact live request and no initialized values
            // remain, as required by the caller (C5–C6, C10).
            unsafe { self.allocator.release(old_pointer, old_request) };
            return Ok(());
        }

        let new_request = request_for::<T>(new_capacity)?;
        if self.capacity == 0 {
            let (pointer, request) = allocate_raw_parts(&self.allocator, new_request)?;
            self.pointer = pointer.cast::<T>();
            self.capacity = new_capacity;
            self.request = Some(request);
            return Ok(());
        }
        let Some(old_request) = self.request else {
            return Err(ReserveError::Alloc(AllocError::corrupt_state()));
        };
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
        let pointer = unsafe {
            self.allocator
                .try_resize(self.pointer.cast::<u8>(), old_request, new_request, &ranges)
        }?;
        self.pointer = pointer.cast::<T>();
        self.capacity = new_capacity;
        self.request = Some(new_request);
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
        if initialized > self.capacity
            || new_capacity < initialized
            || (self.capacity == 0 && head != 0)
            || (self.capacity > 0 && head >= self.capacity)
        {
            return Err(ReserveError::CapacityOverflow);
        }
        if size_of::<T>() == 0 || new_capacity == self.capacity {
            return Ok(());
        }
        if new_capacity == 0 {
            let Some(old_request) = self.request.take() else {
                return Err(ReserveError::Alloc(AllocError::corrupt_state()));
            };
            let old_pointer = self.pointer.cast::<u8>();
            self.pointer = NonNull::dangling();
            self.capacity = 0;
            // SAFETY: The buffer uniquely owns the exact live request and contains no initialized
            // values, as required by the caller (C5–C6, C10).
            unsafe { self.allocator.release(old_pointer, old_request) };
            return Ok(());
        }

        let new_request = request_for::<T>(new_capacity)?;
        if self.capacity == 0 {
            let (pointer, request) = allocate_raw_parts(&self.allocator, new_request)?;
            self.pointer = pointer.cast::<T>();
            self.capacity = new_capacity;
            self.request = Some(request);
            return Ok(());
        }
        let Some(old_request) = self.request else {
            return Err(ReserveError::Alloc(AllocError::corrupt_state()));
        };
        let first_len = initialized.min(self.capacity - head);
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
        let pointer = unsafe {
            self.allocator
                .try_resize(self.pointer.cast::<u8>(), old_request, new_request, &ranges)
        }?;
        self.pointer = pointer.cast::<T>();
        self.capacity = new_capacity;
        self.request = Some(new_request);
        Ok(())
    }
}

impl<T, A: Release> Drop for RawBuffer<T, A> {
    fn drop(&mut self) {
        if let Some(request) = self.request.take() {
            // SAFETY: `request` is stored with the unique block returned to this exact allocator.
            unsafe { self.allocator.release(self.pointer.cast::<u8>(), request) };
        }
    }
}

/// Drops an initialized prefix unless ownership is transferred to its consumer.
///
/// If an element destructor panics during cleanup, the current element is not retried and the
/// remaining initialized values may leak. This guard does not provide cleanup after that panic.
pub struct InitGuard<T> {
    pointer: NonNull<T>,
    initialized: usize,
    capacity: usize,
    marker: PhantomData<T>,
}

impl<T> InitGuard<T> {
    /// Begins tracking an empty initialized prefix in caller-owned storage.
    ///
    /// # Safety
    /// `pointer` must be aligned. For non-zero-sized `T` and non-zero `capacity`, it must designate
    /// `capacity` consecutive, currently uninitialized slots in live writable storage. The caller
    /// must keep that storage valid and exclusively owned for the guard's lifetime, and must not
    /// read, write, move, or
    /// drop any slot that the guard initializes unless ownership is transferred with `disarm`.
    /// Pointer arithmetic for the full slot range must be valid. For zero capacity, no live
    /// allocation is required because no slot is accessed. For zero-sized `T`, each logical write
    /// must represent a distinct owned value even though the slots have no byte extent
    /// (C1–C3, C7, C11).
    pub unsafe fn new(pointer: NonNull<T>, capacity: usize) -> Self {
        Self {
            pointer,
            initialized: 0,
            capacity,
            marker: PhantomData,
        }
    }

    /// Writes a value into the next uninitialized slot and starts owning it.
    pub fn try_push(&mut self, value: T) -> Result<(), T> {
        if self.initialized == self.capacity {
            return Err(value);
        }
        // SAFETY: `initialized < capacity`; the constructor's contract makes this slot writable
        // and the prefix invariant means it is currently uninitialized (C1–C3, C7, C11).
        unsafe { self.pointer.as_ptr().add(self.initialized).write(value) };
        self.initialized += 1;
        Ok(())
    }

    /// Returns the number of values currently owned by this guard.
    pub const fn initialized(&self) -> usize {
        self.initialized
    }

    /// Transfers the initialized prefix to another owner and disables cleanup.
    pub fn disarm(mut self) -> usize {
        let initialized = self.initialized;
        self.initialized = 0;
        initialized
    }
}

impl<T> Drop for InitGuard<T> {
    fn drop(&mut self) {
        while self.initialized > 0 {
            self.initialized -= 1;
            // SAFETY: The guard owns exactly the initialized prefix; decrementing first prevents
            // a panicking destructor from being retried during unwind (C5–C7, C11).
            unsafe { self.pointer.as_ptr().add(self.initialized).drop_in_place() };
        }
    }
}
