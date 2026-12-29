//! A failed call must be rejected for the intended bound or retired name.
use kernel::Release;

#[cfg(feature = "string")]
pub fn old_string_capacity<A: Release>(text: &ax::string::String<A>) -> usize {
    text.capacity()
}

#[cfg(feature = "deque")]
pub fn old_ring_capacity<T, A: Release>(ring: &ax::deque::VecDeque<T, A>) -> usize {
    ring.capacity()
}

#[cfg(feature = "binary-heap")]
pub fn old_heap_capacity<T, A: Release>(heap: &ax::binary_heap::BinaryHeap<T, A>) -> usize {
    heap.capacity()
}

#[cfg(feature = "deque")]
pub fn not_copy<T, A: Release>(ring: &mut ax::deque::VecDeque<T, A>, input: &[T]) {
    let _ = ring.try_extend_from_slice_with(input, kernel::typed::ReservePolicy::grow());
}

fn main() {}
