use ax::deque::{LinkedList, VecDeque};
use kernel::Release;

pub fn invalidate<A: Release>(queue: &mut VecDeque<u8, A>, list: &mut LinkedList<u8, A>) {
    let mut shared = (&*queue).into_iter();
    queue.pop_front();
    let _ = shared.next();
    let mut unique = (&mut *list).into_iter();
    list.pop_front();
    let _ = unique.next();
}

fn main() {}
