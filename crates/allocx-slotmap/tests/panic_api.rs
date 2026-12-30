#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_slotmap::{SlotKey, SlotMap};
use allocx_testkit::FaultInjectingAllocator;
use core::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind};

struct CustomTag;

#[test]
fn only_published_values_receive_keys() {
    let mut t = SlotMap::<_, _, SlotKey<CustomTag>>::with_capacity_and_key_in(1, HostSystem);
    t.reserve(2);
    let first = t.insert(8);
    assert_eq!(t.remove(first), Some(8));
    let next = t.insert(9);
    assert_ne!(first, next);
    assert_eq!(t.get(first), None);
    assert_eq!(t.get(next), Some(&9));
    let a = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let mut t = SlotMap::with_capacity_in(0, &a);
    let failure = catch_unwind(AssertUnwindSafe(|| t.insert(8))).expect_err("refused slot");
    let message = failure.downcast_ref::<String>().expect("diagnostic text");
    assert!(message.contains("SlotMap::insert"));
    assert!(message.contains("first=exhausted"));
    assert_eq!(a.requests_seen(), 1);
    assert_eq!(t.issued_slot_span(), 0);
    assert_eq!(t.insert(8), SlotMap::new_in(HostSystem).insert(8));
}

struct PanicDrop;

impl Drop for PanicDrop {
    fn drop(&mut self) {
        panic!("input's own destructor");
    }
}

#[test]
fn rejected_value_is_dropped_before_the_adapter_panics() {
    let a = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let mut t = SlotMap::new_in(&a);
    // Starting the adapter's panic before dropping the rejected input would
    // abort on a double panic rather than propagate the user's payload.
    let e =
        catch_unwind(AssertUnwindSafe(|| t.insert(PanicDrop))).expect_err("rejected value unwinds");
    assert_eq!(e.downcast_ref::<&str>(), Some(&"input's own destructor"));
    assert_eq!(t.issued_slot_span(), 0);
    assert_eq!(a.requests_seen(), 1);
}
