use ax::hash::{HashMap, HashSet};
use kernel::{Release, TryDefaultIn};
use std::hash::BuildHasher;

fn missing<A: Release, S: BuildHasher>(a: A, b: A) {
    let _ = <HashMap<u8, u8, A, S> as TryDefaultIn>::try_default_in(a);
    let _ = <HashSet<u8, A, S> as TryDefaultIn>::try_default_in(b);
}

fn main() {}
