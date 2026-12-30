//! Same-domain movement without copying payloads. For timing and allocator
//! call counts use scripts/bench.py run -p allocx-deque --part list.

use std::{alloc::Layout, mem::MaybeUninit};

use allocx_arena::{Arena, Bump};
use allocx_buffer::BufferSource;
use allocx_core::{AllocRequest, Domain};
use allocx_deque::LinkedList;

enum Input {}

enum Output {}

fn main() {
    let mut region = [MaybeUninit::uninit(); 1024];
    let layout = Layout::array::<u8>(region.len()).expect("layout");
    let request = AllocRequest::try_new(layout).expect("request");
    let arena = Arena::try_new_in(BufferSource::new(&mut region), request, Bump)
        .unwrap_or_else(|_| panic!("arena"));
    let domain = Domain::new(arena);
    let mut left = LinkedList::new_in(domain.handle().tagged::<Output>());
    let mut right = LinkedList::new_in(domain.handle().tagged::<Input>());
    left.try_extend(&mut [1, 4].into_iter()).expect("ends");
    right.try_extend(&mut [2, 3].into_iter()).expect("middle");
    left.try_splice(1, &mut right).expect("same domain");
    assert!(left.iter().copied().eq(1..=4));
    assert!(right.is_empty());
    right.try_append(&mut left).expect("same domain");
    assert!(left.is_empty());
    assert!(right.iter().copied().eq(1..=4));
}
