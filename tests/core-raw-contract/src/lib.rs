#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, BlockGuard, OwnedBlock, RawBuffer, Release, ReserveError,
    typed::{Granted, OwnedPrefix, PrefixImpl},
};

/// Exercises the Core raw ownership API from an independent `no_std` consumer.
pub fn exercise<A: Release>(allocator: A, request: AllocRequest) -> Result<usize, ReserveError> {
    let guard = BlockGuard::try_new(&allocator, request).map_err(ReserveError::from)?;
    let (_, pointer) = guard.into_raw_parts();
    // SAFETY: The guard transferred the unique block and its exact request to this function.
    unsafe { allocator.release(pointer) };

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

/// Exercises the explicit ceiling from an external no_std consumer.
/// Both owner and endpoint remain paired on success and failure.
pub fn exercise_grant<A: Release>(allocator: &A, goal: AllocGoal) -> Result<usize, ReserveError> {
    let mut bytes =
        OwnedBlock::try_new_in(goal, allocator).map_err(|(error, _)| ReserveError::from(error))?;
    let last = bytes.granted_len() - 1;
    bytes.bytes_mut()[last].write(5);
    drop(bytes);
    let mut owner = PrefixImpl::<u8, _, Granted>::new(allocator);
    owner.try_set_capacity_with_ceiling(1, 16)?;
    owner
        .try_push_reserved(42)
        .map_err(|_| ReserveError::CapacityOverflow)?;
    Ok(owner.into_remainder().count())
}
