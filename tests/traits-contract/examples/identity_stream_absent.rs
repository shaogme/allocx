use kernel::{Release, TryFromIterIn};

#[cfg(feature = "indextree")]
fn forest<A: Release>() {
    fn require<C: TryFromIterIn>() {}
    require::<ax::indextree::Forest<u8, A>>();
}

#[cfg(feature = "graph")]
fn graph<A: Release>() {
    fn require<C: TryFromIterIn>() {}
    require::<ax::graph::DiGraph<u8, u8, A, A>>();
}

fn main() {}
