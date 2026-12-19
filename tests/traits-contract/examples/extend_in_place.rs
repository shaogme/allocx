// Appending uses the receiver's allocator, never an implicit default allocator.
#[cfg(feature = "thinvec")]
pub fn extend_values<T, A: kernel::Release>(receiver: &mut ax::thinvec::ThinVec<T, A>, item: T) {
    receiver.extend(core::iter::once(item));
}

#[cfg(feature = "bitvec")]
pub fn extend_bits<A: kernel::Release>(receiver: &mut ax::bitvec::BitVec<A>, bit: bool) {
    receiver.extend(core::iter::once(bit));
}

fn main() {}
