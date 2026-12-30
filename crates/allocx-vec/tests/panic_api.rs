#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_core::AllocError;
use allocx_testkit::{GrantFault, GrantRecorder};
use allocx_vec::Vec;
use core::{cell::Cell, ops::Range};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    thread::panicking,
};

#[test]
fn reserve_and_shrink_match_fallible_calls_and_renew_exactly() {
    // Independent endpoints make an extra allocation or renewal observable.
    let pa = GrantRecorder::<_, 2>::new(HostSystem);
    let fa = GrantRecorder::<_, 2>::new(HostSystem);
    let mut p = Vec::with_capacity_in(1, &pa);
    let mut f = Vec::try_with_capacity_in(1, &fa).expect("initial");
    p.reserve(7);
    f.try_reserve(7).expect("reserve");
    p.extend_from_slice(&[3_u16, 5]);
    f.try_extend_from_slice(&[3_u16, 5]).expect("append");
    p.shrink_request();
    f.try_shrink_request().expect("request");
    p.shrink_exact();
    f.try_shrink_exact().expect("exact");
    assert_eq!(p.as_slice(), f.as_slice());
    assert_eq!((p.requested_bytes(), p.granted_bytes()), (4, 4));
    assert_eq!(
        (pa.generation(), pa.resizes()),
        (fa.generation(), fa.resizes())
    );
    assert_eq!(pa.last_goal(), fa.last_goal());

    pa.inject(GrantFault::Refuse(AllocError::exhausted()));
    assert!(catch_unwind(AssertUnwindSafe(|| p.extend_from_slice(&[7]))).is_err());
    assert_eq!(p.as_slice(), &[3, 5]);
    assert_eq!(p.allocation_request(), f.allocation_request());
    drop((p, f));
    assert_eq!(
        [pa.live(), fa.live(), pa.mismatches(), fa.mismatches()],
        [0, 0, 0, 0]
    );
}

struct CountedTail<'a> {
    range: Range<usize>,
    next_called: &'a Cell<bool>,
    dropped_outside_panic: &'a Cell<bool>,
}

impl Iterator for CountedTail<'_> {
    type Item = u64;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_called.set(true);
        self.range.next().map(|_| 0)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.range.size_hint()
    }
}

impl Drop for CountedTail<'_> {
    fn drop(&mut self) {
        self.dropped_outside_panic.set(!panicking());
    }
}

#[test]
fn initial_reservation_failure_drops_owned_iterator_before_reporting() {
    let next = Cell::new(false);
    let dropped = Cell::new(false);
    let err = catch_unwind(AssertUnwindSafe(|| {
        let _: Vec<_, HostSystem> = CountedTail {
            range: 0..usize::MAX,
            next_called: &next,
            dropped_outside_panic: &dropped,
        }
        .collect();
    }))
    .expect_err("reservation should overflow");
    let message = err.downcast_ref::<String>().expect("formatted panic");
    assert!(message.contains("Vec::from_iter"));
    assert!(message.contains("capacity-overflow"));
    assert!(!next.get());
    assert!(dropped.get());
}

#[test]
fn invalid_positions_distinguish_insert_from_drain_without_displaying_input() {
    let mut v = Vec::<u8, _>::new_in(HostSystem);
    let error = catch_unwind(AssertUnwindSafe(|| v.insert(9, 123))).expect_err("position");
    let text = error.downcast_ref::<String>().expect("report");
    for part in ["Vec::insert", "index=9", "len=0", "unit=elements"] {
        assert!(text.contains(part));
    }
    let error = catch_unwind(AssertUnwindSafe(|| {
        drop(v.drain(0..1));
    }))
    .expect_err("range");
    let text = error.downcast_ref::<String>().expect("report");
    assert!(text.contains("Vec::drain"));
    assert!(text.contains("invalid-bounds"));
    assert!(v.is_empty());
}
