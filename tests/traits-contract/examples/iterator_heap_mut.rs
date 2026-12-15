use ax::binary_heap::BinaryHeap;
use kernel::Release;

pub fn unsorted<A: Release>(heap: &mut BinaryHeap<u8, A>) {
    for element in heap {
        *element = 0;
    }
}

fn main() {}
