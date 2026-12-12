use ax::vec::Vec;
use kernel::Release;

fn requires_clone<T: Clone>() {}

fn check<A: Release + Clone>() {
    requires_clone::<Vec<u8, A>>();
}

fn main() {}
