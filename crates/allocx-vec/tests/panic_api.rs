#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_core::AllocError;
use allocx_testkit::{GrantFault, GrantRecorder};
use allocx_vec::Vec;
use std::panic::{AssertUnwindSafe, catch_unwind};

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
