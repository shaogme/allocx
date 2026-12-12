use ax::vec::Vec;
use kernel::{Release, ReserveError, TryCloneIn};

fn escape<A: Release + 'static>(
    value: &Vec<u8, A>,
    allocator: &A,
) -> Result<Vec<u8, &'static A>, ReserveError> {
    TryCloneIn::try_clone_in(value, allocator)
}

fn main() {}
