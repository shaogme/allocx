use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::{AllocError, ExactOnly};
use allocx_quota::{Quota, QuotaLimits, QuotaStats};
use allocx_shard::{FixedHome, FixedPools, ProbePolicy};
use allocx_slab::{Inline, Slab, SlabOptions};
use allocx_testkit::{GrantFault, GrantRecorder};
use allocx_thinvec::{GrantPolicy, Growth, ReservePolicy, ThinVec};
use core::mem::{MaybeUninit, align_of};
use std::panic::{AssertUnwindSafe, catch_unwind};

#[repr(align(65536))]
struct Bytes([MaybeUninit<u8>; 65536]);

impl Bytes {
    fn new() -> Self {
        Self([MaybeUninit::uninit(); 65536])
    }

    fn buddy(&mut self) -> Buddy<BufferSource<'_>, Inline64K> {
        let geo = Geometry::try_new(
            BuddyOptions {
                root_order: 16,
                min_order: 4,
            },
            1,
        )
        .expect("geometry");
        Buddy::try_new_in(BufferSource::new(&mut self.0), geo, Inline64K::new()).expect("buddy")
    }
}

#[test]
fn moves_all_granted_tail_under_real_buddy_and_unwinds_before_commit() {
    let mut bytes = Bytes::new();
    let buddy = bytes.buddy();
    let rec = GrantRecorder::<_, 1>::new(&buddy);
    let mut v = ThinVec::<u64, _>::try_with_capacity_in(1, &rec).expect("initial");
    let count = v.usable_capacity();
    assert!(count > 1);
    for i in 0..count {
        v.try_push_reserved(i as u64).expect("grant");
    }
    let old = v.as_ptr();
    let q = v.requested_bytes();
    let g = v.granted_bytes();
    rec.inject(GrantFault::Refuse(AllocError::exhausted()));
    assert_eq!(v.try_push(223).expect_err("refuse").into_value(), 223);
    rec.inject(GrantFault::Callback(|| panic!("injected")));
    assert!(catch_unwind(AssertUnwindSafe(|| v.try_reserve(1))).is_err());
    assert_eq!(
        (
            v.as_ptr(),
            [v.requested_bytes(), v.granted_bytes(), v.len()]
        ),
        (old, [q, g, count])
    );
    v.try_push(223).expect("retry");
    assert_ne!(v.as_ptr(), old);
    for (i, e) in v.as_slice()[..count].iter().enumerate() {
        assert_eq!(*e, i as u64);
    }
    assert_eq!(v[count], 223);
    assert_eq!(rec.generation(), 2);
    drop(v);
    assert_eq!(
        [rec.live(), rec.mismatches(), buddy.live_blocks()],
        [0, 0, 0]
    );
}

#[test]
fn same_address_slab_renewal_partial_tail_and_exact_shrink() {
    let mut bytes = Bytes::new();
    let buddy = bytes.buddy();
    let probe = ThinVec::<u64, _>::try_with_capacity_in(1, ExactOnly::new(&buddy)).expect("probe");
    let q = probe.requested_bytes();
    drop(probe);
    let slab = Slab::try_indexed_in(
        &buddy,
        SlabOptions {
            slot_size: q + 17,
            slot_align: align_of::<u64>(),
            slab_size: 1024,
        },
        Inline::<1>::new(),
    )
    .expect("slab");
    let rec = GrantRecorder::<_, 1>::new(&slab);
    let mut v =
        ThinVec::<u64, _>::try_with_capacity_with_policy_in(1, &rec, ReservePolicy::exact())
            .expect("one");
    let old = v.as_ptr();
    v.try_push_reserved(10).expect("one");
    v.try_push_with(11, ReservePolicy::known())
        .expect("same slot");
    assert_eq!(old, v.as_ptr());
    assert_eq!(v.requested_capacity(), 2);
    assert_eq!(v.usable_capacity(), 3);
    assert_eq!(v.granted_bytes(), q + 17);
    v.try_push_with(12, ReservePolicy::exact()).expect("tail");
    assert_eq!(rec.generation(), 2);
    rec.inject(GrantFault::Refuse(AllocError::exhausted()));
    assert!(v.try_shrink_exact().is_err());
    assert_eq!(v.as_slice(), [10, 11, 12]);
    v.try_shrink_exact().expect("raise minimum");
    assert_eq!(v.requested_capacity(), 3);
    assert_eq!(v.granted_bytes(), q + 16);
    v.truncate(1);
    v.try_shrink_request().expect("lower minimum");
    assert_eq!(v.requested_capacity(), 1);
    assert!(v.granted_bytes() <= q + 16);
    assert_eq!(v[0], 10);
    drop(v);
    assert_eq!((rec.live(), rec.mismatches()), (0, 0));
}

#[test]
fn real_quota_separates_request_and_access_including_header() {
    let mut bytes = Bytes::new();
    let buddy = bytes.buddy();
    let probe = ThinVec::<u64, _>::try_with_capacity_in(1, &buddy).expect("probe");
    let q = probe.requested_bytes();
    let g = probe.granted_bytes();
    let n = probe.usable_capacity();
    drop(probe);
    assert!(n > 1);
    let quota = Quota::with_access_limit(&buddy, QuotaLimits::new(q, 1), g);
    let rec = GrantRecorder::<_, 1>::new(&quota);
    let mut v = ThinVec::try_with_capacity_in(1, &rec).expect("quota");
    for i in 0..n {
        v.try_push(i as u64).expect("authorized");
    }
    assert_eq!(quota.stats().live_requested_bytes(), q);
    assert_eq!(quota.stats().live_accessible_bytes(), g);
    assert!(v.try_shrink_exact().is_err());
    assert!(v.try_push(42).is_err());
    assert_eq!(v.len(), n);
    assert_eq!(v.requested_bytes(), q);
    assert_eq!(v.granted_bytes(), g);
    drop(v);
    assert_eq!((rec.live(), rec.mismatches()), (0, 0));
    assert_eq!(quota.stats(), QuotaStats::default());
    let p = ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: q + 1 });
    let b = ThinVec::<u64, _>::try_with_capacity_with_policy_in(1, &buddy, p).expect("bounded");
    assert_eq!(b.usable_capacity(), 1);
}

#[test]
fn sharded_pool_routes_the_full_receipt_after_growth() {
    let mut bytes = vec![MaybeUninit::uninit(); 3 * 65536];
    let pool = FixedPools::<2>::try_buddy(&mut bytes, FixedHome::new(0), ProbePolicy::OnlyHome)
        .expect("pool");
    let lane = pool.lane(1).expect("lane");
    let rec = GrantRecorder::<_, 1>::new(&lane);
    let mut v = ThinVec::new_in(&rec);
    for i in 0..32 {
        v.try_push(i as u64).expect("push");
    }
    assert!(v.granted_bytes() >= v.requested_bytes());
    drop(v);
    assert_eq!((rec.live(), rec.mismatches()), (0, 0));
}

#[cfg(feature = "panic-api")]
#[test]
fn panic_api_consumes_buddy_grant_then_rejects_without_reissuing_the_old_block() {
    let mut bytes = Bytes::new();
    let buddy = bytes.buddy();
    let a = GrantRecorder::<_, 1>::new(&buddy);
    let mut v = ThinVec::<u64, _>::with_capacity_in(1, &a);
    let usable = v.usable_capacity();
    assert!(usable > 1);
    v.extend(0..usable as u64);
    let old = (v.as_ptr(), v.allocation_request());
    let grant = v.granted_bytes();
    a.inject(GrantFault::Refuse(AllocError::exhausted()));
    assert!(catch_unwind(AssertUnwindSafe(|| v.push(111))).is_err());
    assert_eq!(old, (v.as_ptr(), v.allocation_request()));
    assert_eq!(grant, v.granted_bytes());
    assert!(v.as_slice().iter().copied().eq(0..usable as u64));
    drop(v);
    assert_eq!([a.live(), a.mismatches(), buddy.live_blocks()], [0, 0, 0]);
}
