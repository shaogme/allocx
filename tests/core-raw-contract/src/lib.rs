#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::ptr::NonNull;

use allocx_core::{
    AllocError, AllocRequest, BlockGuard, InitGuard, RawBuffer, Release, ReserveError,
};

/// Exercises the Core raw ownership API from an independent `no_std` consumer.
pub fn exercise<A: Release>(allocator: A, request: AllocRequest) -> Result<usize, ReserveError> {
    let guard = BlockGuard::try_new(&allocator, request).map_err(ReserveError::from)?;
    let (pointer, request) = guard.into_raw_parts();
    // SAFETY: The guard transferred the unique block and its exact request to this function.
    unsafe { allocator.release(pointer, request) };

    let mut buffer = RawBuffer::<u8, A>::try_with_capacity(2, allocator)?;
    let Some(pointer) = NonNull::new(buffer.as_mut_ptr()) else {
        return Err(ReserveError::Alloc(AllocError::corrupt_state()));
    };
    // SAFETY: The buffer owns two aligned, writable, uninitialized `u8` slots.
    let mut initialized = unsafe { InitGuard::new(pointer, 2) };
    initialized
        .try_push(1)
        .map_err(|_| ReserveError::Alloc(AllocError::corrupt_state()))?;
    let count = initialized.disarm();
    if count > buffer.capacity() {
        return Err(ReserveError::Alloc(AllocError::corrupt_state()));
    }
    Ok(buffer.capacity())
}
