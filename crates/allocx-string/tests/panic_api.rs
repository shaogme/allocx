#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_core::AllocError;
use allocx_string::String;
use allocx_testkit::{GrantFault, GrantRecorder};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    string::String as PanicText,
};

#[test]
fn append_has_the_same_byte_requests_and_rejects_non_boundaries_before_allocation() {
    let pa = GrantRecorder::<_, 2>::new(HostSystem);
    let fa = GrantRecorder::<_, 2>::new(HostSystem);
    let mut p = String::with_capacity_in(2, &pa);
    let mut f = String::try_with_capacity_in(2, &fa).expect("initial");
    p.reserve(9);
    f.try_reserve(9).expect("reserve");
    p.push('é');
    f.try_push('é').expect("char");
    p.push_str("日");
    f.try_push_str("日").expect("text");
    p.insert_str(2, "x");
    f.try_insert_str(2, "x").expect("insert");
    assert_eq!(p.as_str(), f.as_str());
    let count = pa.resizes();
    assert_eq!((pa.generation(), count), (fa.generation(), fa.resizes()));
    assert_eq!(pa.last_goal(), fa.last_goal());

    pa.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
    for (index, reason) in [
        (1, "not-char-boundary byte_index=1"),
        (7, "index=7 len=6 unit=bytes"),
    ] {
        let err = catch_unwind(AssertUnwindSafe(|| p.insert_str(index, "bad")))
            .expect_err("invalid UTF-8 position");
        let message = err.downcast_ref::<PanicText>().expect("reported failure");
        assert!(message.contains("String::insert_str"));
        assert!(message.contains(reason));
    }
    assert_eq!(count, pa.resizes());
    let error = catch_unwind(AssertUnwindSafe(|| p.reserve(1000))).expect_err("rejected by quota");
    assert!(
        error
            .downcast_ref::<PanicText>()
            .expect("reported failure")
            .contains("quota-exceeded")
    );
    assert_eq!(p.as_str(), "éx日");
    drop((p, f));
    assert_eq!(
        [pa.live(), fa.live(), pa.mismatches(), fa.mismatches()],
        [0, 0, 0, 0]
    );
    assert_eq!(String::from_str_in("日本語", HostSystem).as_str(), "日本語");
}
