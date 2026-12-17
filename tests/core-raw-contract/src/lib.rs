#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use allocx_core::{
    AllocError, AllocRequest, BlockGuard, RawBuffer, Release, ReserveError, typed::OwnedPrefix,
};

/// Exercises the Core raw ownership API from an independent `no_std` consumer.
pub fn exercise<A: Release>(allocator: A, request: AllocRequest) -> Result<usize, ReserveError> {
    let guard = BlockGuard::try_new(&allocator, request).map_err(ReserveError::from)?;
    let (pointer, request) = guard.into_raw_parts();
    // SAFETY: The guard transferred the unique block and its exact request to this function.
    unsafe { allocator.release(pointer, request) };

    let buffer = RawBuffer::<u8, _>::try_with_capacity(2, &allocator)?;
    let capacity = buffer.capacity();
    drop(buffer);
    let mut owner = OwnedPrefix::try_with_capacity_recovering_allocator(capacity, allocator)
        .map_err(|(error, _)| error)?;
    owner
        .try_push_reserved(1u8)
        .map_err(|_| ReserveError::CapacityOverflow)?;
    if owner.into_remainder().next() != Some(1) {
        return Err(ReserveError::Alloc(AllocError::corrupt_state()));
    }
    Ok(capacity)
}
