#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_rangemap::{RangeMap, RangeSet};
use allocx_testkit::FaultInjectingAllocator;
use core::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind};

#[test]
fn editing_reuses_the_transaction_and_invalid_ranges_do_not_commit() {
    let mut m = RangeMap::new_in(HostSystem);
    m.assign_or_panic(0..10, 1);
    m.assign_or_panic(3..7, 2);
    m.erase_or_panic(5..7);
    let snapshot = || {
        m.segments()
            .map(|s| (*s.start..*s.end_exclusive, *s.value))
            .collect::<Vec<_>>()
    };
    let before = snapshot();
    assert_eq!(before, [(0..3, 1), (3..5, 2), (7..10, 1)]);
    assert!(catch_unwind(AssertUnwindSafe(|| m.assign_or_panic(7..7, 9))).is_err());
    assert!(
        m.segments()
            .map(|s| (*s.start..*s.end_exclusive, *s.value))
            .eq(before)
    );
    let mut s = RangeSet::new_in(HostSystem);
    s.cover_or_panic(1..4);
    s.cover_or_panic(4..8);
    assert!(catch_unwind(AssertUnwindSafe(|| s.uncover_or_panic(0..0))).is_err());
    s.uncover_or_panic(2..3);
    assert!(s.ranges().map(|r| *r.start..*r.end).eq([1..2, 3..8]));
}

#[test]
fn rejected_reservation_preserves_the_empty_mapping() {
    let a = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let mut m = RangeMap::new_in(&a);
    assert!(catch_unwind(AssertUnwindSafe(|| m.assign_or_panic(1..4, 7))).is_err());
    assert_eq!(a.requests_seen(), 1);
    assert!(m.is_empty());
    m.assign_or_panic(1..4, 7);
    assert_eq!(m.value_at(&3), Some(&7));
}
