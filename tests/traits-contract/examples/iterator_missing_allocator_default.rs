use kernel::Release;

#[cfg(feature = "deque")]
pub fn list<A: Release>() -> ax::deque::LinkedList<u32, A> {
    [1, 2].into_iter().collect()
}

#[cfg(feature = "thinvec")]
pub fn thin<A: Release>() -> ax::thinvec::ThinVec<u32, A> {
    [1, 2].into_iter().collect()
}

#[cfg(feature = "bitvec")]
pub fn bits<A: Release>() -> ax::bitvec::BitVec<A> {
    [false, true].into_iter().collect()
}

fn main() {}
