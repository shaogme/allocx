#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_btree::{BPlus, BTreeMap, BTreeSet, Backend, Classic, InsertOutcome, SetInsertOutcome};
use allocx_testkit::FaultInjectingAllocator;
use core::{cell::Cell, num::NonZeroUsize, ops::Bound::Excluded};
use std::panic::{AssertUnwindSafe, catch_unwind};

fn ordering<B: Backend>() {
    let mut m = BTreeMap::<_, _, _, B>::with_backend_in(HostSystem);
    assert!(matches!(m.insert("beta", 2), InsertOutcome::Inserted));
    assert!(matches!(
        m.insert("beta", 3),
        InsertOutcome::Replaced { old_value: 2, .. }
    ));
    let calls = Cell::new(0);
    for k in ["beta", "alpha"] {
        m.entry(k).or_insert_with(|| {
            calls.set(calls.get() + 1);
            4
        });
    }
    assert_eq!(calls.get(), 1);
    for (_, n) in m.range_mut(..="alpha") {
        *n += 1;
    }
    assert!(m.range::<str, _>(..).map(|(_, &n)| n).eq([5, 3]));
    let error = catch_unwind(AssertUnwindSafe(|| {
        let _ = m.range::<str, _>((Excluded("beta"), Excluded("beta")));
    }))
    .expect_err("invalid bounds");
    let message = error.downcast_ref::<String>().expect("formatted report");
    assert!(message.contains("BTreeMap::range: invalid-bounds"));
    assert!(!message.contains("beta"));
    let error = catch_unwind(AssertUnwindSafe(|| m["secret-missing-key"])).expect_err("absent key");
    let message = error.downcast_ref::<String>().expect("formatted report");
    assert!(message.contains("BTreeMap::index: missing-key"));
    assert!(!message.contains("secret-missing-key"));
    let mut s = BTreeSet::<_, _, B>::with_backend_in(HostSystem);
    assert!(matches!(s.insert(9), SetInsertOutcome::Inserted));
    assert!(matches!(s.insert(9), SetInsertOutcome::AlreadyPresent(9)));
    assert!(s.range(9..=9).eq([&9]));
}

#[test]
fn both_backends_preserve_outcomes_bounds_and_lazy_entries() {
    ordering::<BPlus>();
    ordering::<Classic>();
}

fn refusal<B: Backend>() {
    let fail = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let mut m = BTreeMap::<_, _, _, B>::with_backend_in(&fail);
    assert!(catch_unwind(AssertUnwindSafe(|| m.insert(1, 2))).is_err());
    assert!(m.is_empty());
    assert_eq!(fail.requests_seen(), 1);
    assert!(matches!(m.insert(1, 2), InsertOutcome::Inserted));
}

#[test]
fn allocation_refusal_does_not_insert_or_retry() {
    refusal::<BPlus>();
    refusal::<Classic>();
}
