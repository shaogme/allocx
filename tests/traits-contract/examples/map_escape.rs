use ax::vec::Vec;
use kernel::{MapBuildError, Release, TryMapIn};

fn escape<A: Release + 'static>(
    value: &Vec<u8, A>,
    allocator: &A,
) -> Result<Vec<u32, &'static A>, MapBuildError<()>> {
    TryMapIn::try_map_in(value, allocator, |v| Ok(u32::from(*v)))
}

fn main() {}
