use ax::deque::{IntoIter, LinkedList, LinkedListIntoIter, VecDeque};
use kernel::Release;

pub fn ring<A: Release>(alloc: A) -> IntoIter<u8, &'static A> {
    VecDeque::new_in(&alloc).into_iter()
}

pub fn list<A: Release>(alloc: A) -> LinkedListIntoIter<u8, &'static A> {
    LinkedList::new_in(&alloc).into_iter()
}

fn main() {}
