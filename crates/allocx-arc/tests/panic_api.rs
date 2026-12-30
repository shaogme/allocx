#![cfg(feature = "panic-api")]

use allocx_arc::Arc;
use allocx_bench::HostSystem;
use allocx_testkit::FaultInjectingAllocator;
use core::{cell::Cell, num::NonZeroUsize};
use std::panic::{AssertUnwindSafe, catch_unwind};

struct Value<'a>(&'a Cell<usize>);

impl Drop for Value<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

#[test]
fn constructor_uses_one_issuance_and_drops_a_rejected_non_debug_value_once() {
    let endpoint = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(2));
    let drops = Cell::new(0);
    let first = Arc::new_in(Value(&drops), &endpoint);
    let failure = catch_unwind(AssertUnwindSafe(|| {
        let _ = Arc::new_in(Value(&drops), &endpoint);
    }))
    .expect_err("the second allocation is refused");
    let message = failure.downcast_ref::<String>().expect("diagnostic text");
    assert!(message.contains("Arc::new_in"));
    assert!(message.contains("first=exhausted"));
    assert!(message.contains("final=exhausted"));
    assert_eq!((endpoint.requests_seen(), drops.get()), (2, 1));
    drop(first);
    assert_eq!(drops.get(), 2);
}

#[test]
fn an_expired_weak_is_not_a_diagnostic_failure() {
    let owner = Arc::new_in(17_u32, HostSystem);
    let weak = Arc::downgrade(&owner);
    drop(owner);
    assert!(weak.upgrade().is_none());
}
