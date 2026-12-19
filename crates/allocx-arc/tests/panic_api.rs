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
    assert!(catch_unwind(AssertUnwindSafe(|| Arc::new_in(Value(&drops), &endpoint))).is_err());
    assert_eq!((endpoint.requests_seen(), drops.get()), (2, 1));
    drop(first);
    assert_eq!(drops.get(), 2);
}
