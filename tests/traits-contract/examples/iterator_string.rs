use ax::string::String;
use kernel::Release;

pub fn implicit<A: Release>(text: String<A>) {
    for _ in text {}
}

fn main() {}
