#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_binary_heap::BinaryHeap;
use allocx_testkit::FaultInjectingAllocator;
use core::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind};

#[test]
fn rejected_reserve_keeps_heap_and_success_uses_specified_endpoint() {
    let endpoint = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(2));
    let mut heap = BinaryHeap::with_capacity_in(3, &endpoint);
    heap.extend([2, 7, 1]);
    assert!(catch_unwind(AssertUnwindSafe(|| heap.reserve(4))).is_err());
    assert_eq!(endpoint.requests_seen(), 2);
    heap.reserve(4);
    assert_eq!(endpoint.requests_seen(), 3);
    assert_eq!(
        [heap.pop(), heap.pop(), heap.pop()],
        [Some(7), Some(2), Some(1)]
    );
}
