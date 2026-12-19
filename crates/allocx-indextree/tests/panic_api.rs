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
    assert!(catch_unwind(AssertUnwindSafe(|| f.insert_at_or_panic(LastChild(old), 4))).is_err());
    assert!(f.roots().eq([last]));
    let first = f.insert_at_or_panic(Before(last), 2);
    assert_ne!(first, old);
    assert!(f.roots().eq([first, last]));
    let fail = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let mut empty = Forest::new_in(&fail);
    assert!(catch_unwind(AssertUnwindSafe(|| empty.insert_at_or_panic(LastRoot, 9))).is_err());
    assert_eq!(fail.requests_seen(), 1);
    assert!(empty.roots().next().is_none());
}
