use ax::hash::{HashMap, HashSet};
use kernel::{Release, TryFromIterIn};
use std::hash::BuildHasher;

pub fn build<A: Release, S: BuildHasher>(allocator: &A) {
    let _ = HashMap::<u32, u32, _, S>::try_from_iter_in([(1, 2)], allocator);
    let _ = <HashSet<u32, _, S> as TryFromIterIn>::try_from_iter_in([1], allocator);
}

pub fn collect<A: Release + Default, S: BuildHasher>() -> HashSet<u32, A, S> {
    [1].into_iter().collect()
}

fn main() {}
