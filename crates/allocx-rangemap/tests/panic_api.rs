#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_rangemap::{EditCause, RangeMap, RangeSet};
use allocx_testkit::FaultInjectingAllocator;
use core::{cell::Cell, cmp::Ordering, num::NonZeroUsize};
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
    let error =
        catch_unwind(AssertUnwindSafe(|| m.assign_or_panic(7..7, 9))).expect_err("empty range");
    assert!(
        error
            .downcast_ref::<String>()
            .is_some_and(|s| s.contains("RangeMap::assign_or_panic: invalid-bounds"))
    );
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
    let error = catch_unwind(AssertUnwindSafe(|| m.assign_or_panic(1..4, 7)))
        .expect_err("injected failure");
    assert!(error.downcast_ref::<String>().is_some_and(|s| {
        s.contains("RangeMap::assign_or_panic: allocation") && s.contains("flags=")
    }));
    assert_eq!(a.requests_seen(), 1);
    assert!(m.is_empty());
    m.assign_or_panic(1..4, 7);
    assert_eq!(m.value_at(&3), Some(&7));
}

#[derive(Clone)]
struct ChangedOrder<'a> {
    rank: u8,
    comparisons: &'a Cell<usize>,
}

impl Eq for ChangedOrder<'_> {}

impl PartialEq for ChangedOrder<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.rank == other.rank
    }
}

impl PartialOrd for ChangedOrder<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ChangedOrder<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        let n = self.comparisons.get();
        self.comparisons.set(n + 1);
        // Flip only after the initial public edit bounds check, so an empty
        // tree's independent key-window preflight observes inconsistent order.
        if n == 0 {
            self.rank.cmp(&other.rank)
        } else {
            other.rank.cmp(&self.rank)
        }
    }
}

#[test]
fn inconsistent_order_reports_the_original_failure_without_replaying_comparisons() {
    let comparisons = Cell::new(0);
    let range = || {
        ChangedOrder {
            rank: 1,
            comparisons: &comparisons,
        }..ChangedOrder {
            rank: 2,
            comparisons: &comparisons,
        }
    };
    let mut map = RangeMap::<_, (), _>::new_in(HostSystem);
    let rejection = map.try_erase(range()).expect_err("inconsistent window");
    assert_eq!(rejection.cause(), EditCause::InconsistentOrder);
    let original = comparisons.replace(0);
    let error = catch_unwind(AssertUnwindSafe(|| map.erase_or_panic(range())))
        .expect_err("same inconsistent window");
    let message = error.downcast_ref::<String>().expect("formatted report");
    assert!(message.contains("RangeMap::erase_or_panic: inconsistent-order"));
    assert_eq!(comparisons.get(), original);
    assert!(map.is_empty());
}
