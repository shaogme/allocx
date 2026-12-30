#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_deque::{LinkedList, VecDeque};
use allocx_testkit::FaultInjectingAllocator;
use core::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind};

#[test]
fn list_cursor_refusal_preserves_gap_and_order() {
    let endpoint = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(3));
    let mut list = LinkedList::new_in(&endpoint);
    list.push_back(2);
    list.push_front(0);
    let mut gap = list.cursor_at_mut(1).expect("interior position");
    let err = catch_unwind(AssertUnwindSafe(|| gap.insert(99))).expect_err("node reservation");
    let msg = err.downcast_ref::<String>().expect("formatted panic");
    assert!(msg.contains("CursorMut::insert"));
    assert!(msg.contains("exhausted"));
    assert_eq!(gap.index(), 1);
    gap.insert(1);
    assert_eq!(endpoint.requests_seen(), 4);
    assert!(list.iter().copied().eq([0, 1, 2]));
}

#[test]
fn wrapped_deque_moves_only_on_valid_growth() {
    let endpoint = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(2));
    let mut q = VecDeque::with_capacity_in(3, &endpoint);
    q.extend([1, 2, 3]);
    assert_eq!(q.pop_front(), Some(1));
    q.push_back(4);
    let err = catch_unwind(AssertUnwindSafe(|| q.insert(4, 99))).expect_err("logical position");
    let msg = err.downcast_ref::<String>().expect("formatted panic");
    assert!(msg.contains("VecDeque::insert"));
    assert!(msg.contains("index=4 len=3 unit=elements"));
    assert_eq!(endpoint.requests_seen(), 1);
    assert!(catch_unwind(AssertUnwindSafe(|| q.reserve(3))).is_err());
    assert!(q.iter().copied().eq([2, 3, 4]));
    q.insert(1, 7);
    assert!(q.iter().copied().eq([2, 7, 3, 4]));
}
