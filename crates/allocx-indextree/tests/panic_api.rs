#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_indextree::{
    Forest,
    Position::{Before, FirstRoot, LastChild, LastRoot},
};
use allocx_testkit::FaultInjectingAllocator;
use core::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind};

#[test]
fn rejected_positions_do_not_change_the_order_or_consume_identity() {
    let mut f = Forest::new_in(HostSystem);
    f.reserve_nodes(4);
    let last = f.insert_at_or_panic(LastRoot, 3);
    let old = f.insert_at_or_panic(FirstRoot, 1);
    assert_eq!(f.remove_promote_children(old), Ok(1));
    for (position, cause) in [
        (LastChild(old), "missing-parent"),
        (Before(old), "missing-anchor"),
    ] {
        let failure = catch_unwind(AssertUnwindSafe(|| f.insert_at_or_panic(position, 4)))
            .expect_err("position is stale");
        let message = failure.downcast_ref::<String>().expect("diagnostic text");
        assert!(message.contains("Forest::insert_at_or_panic"));
        assert!(message.contains(cause));
    }
    assert!(f.roots().eq([last]));
    let first = f.insert_at_or_panic(Before(last), 2);
    assert_ne!(first, old);
    assert!(f.roots().eq([first, last]));
    let fail = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let mut empty = Forest::new_in(&fail);
    let failure = catch_unwind(AssertUnwindSafe(|| empty.insert_at_or_panic(LastRoot, 9)))
        .expect_err("the first root requires storage");
    let message = failure.downcast_ref::<String>().expect("diagnostic text");
    assert!(message.contains("first=exhausted"));
    assert_eq!(fail.requests_seen(), 1);
    assert!(empty.roots().next().is_none());
}
