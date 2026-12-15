use ax::deque::LinkedList;
use kernel::Release;

pub fn collect<A: Release>() -> LinkedList<u32, A> {
    [1, 2].into_iter().collect()
}

fn main() {}
