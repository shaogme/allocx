use ax::vec::Vec;
use kernel::{Release, TryDefault};

fn missing<A: Release>() {
    let _ = <Vec<u8, A> as TryDefault>::try_default();
}

fn main() {}
