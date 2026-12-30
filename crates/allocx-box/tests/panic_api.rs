#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_box::Box;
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
    let first = Box::new_in(Value(&drops), &endpoint);
    let failure = catch_unwind(AssertUnwindSafe(|| {
        let _ = Box::new_in(Value(&drops), &endpoint);
    }))
    .expect_err("the second allocation is refused");
    let message = failure.downcast_ref::<String>().expect("diagnostic text");
    assert!(message.contains("Box::new_in"));
    assert!(message.contains("first=exhausted"));
    assert!(message.contains("final=exhausted"));
    assert_eq!((endpoint.requests_seen(), drops.get()), (2, 1));
    drop(first);
    assert_eq!(drops.get(), 2);
}

struct PanickingDrop<'a>(&'a Cell<usize>);

impl Drop for PanickingDrop<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
        panic!("rejected value destructor")
    }
}

#[test]
fn rejected_value_destructor_runs_before_the_adapter_panics() {
    let endpoint = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let drops = Cell::new(0);
    let Err(payload) = catch_unwind(AssertUnwindSafe(|| {
        let _owner = Box::new_in(PanickingDrop(&drops), &endpoint);
    })) else {
        panic!("the allocator should have refused the value")
    };
    assert_eq!(
        payload.downcast_ref::<&str>(),
        Some(&"rejected value destructor")
    );
    assert_eq!((endpoint.requests_seen(), drops.get()), (1, 1));
}
