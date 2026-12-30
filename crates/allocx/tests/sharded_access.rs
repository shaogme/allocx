//! End-to-end coverage of the complete sharded quota domain, not allocator slack.
#![cfg(all(
    feature = "sharded-quota",
    feature = "buddy",
    feature = "buffer",
    feature = "slab",
    feature = "vec",
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]

#[path = "sharded_access/fixture.rs"]
mod fixture;

#[cfg(feature = "sync")]
#[path = "sharded_access/handoff.rs"]
mod handoff;
#[cfg(feature = "sharded-allocator")]
#[path = "sharded_access/routing.rs"]
mod routing;

use allocx::{
    core::{
        AllocError, Allocate, InPlaceResize, LiveSlot, Release, ReserveError, Trim, TrimReport,
    },
    quota::{Quota, QuotaLimits, ShardedQuota, Watermarks},
    slab::{Inline, Slab},
    vec::{ExactOnly, GrantPolicy, Growth, ReservePolicy, Vec},
};
use allocx_testkit::{GrantFault, GrantRecorder, ModelAllocator, ModelConfig};

use fixture::{Fixture, Storage};

fn rows<A: Release>(v: &mut Vec<[u64; 3], A>, n: u64) {
    for i in 0..n {
        v.try_push([i; 3]).expect("fits");
    }
}

#[test]
fn buddy_vec_distinguishes_default_exact_explicit_and_local_authorization() {
    let mut store = Storage::new();
    let buddy = store.buddy();
    let trace = GrantRecorder::<_, 2>::new(&buddy);
    let limits = QuotaLimits::new(3072, 1);
    let exact = ShardedQuota::<_, 2>::try_new(&trace, limits, Watermarks::global()).expect("exact");
    {
        let mut v = Vec::try_with_capacity_in(128, &exact).expect("exact allocation");
        Fixture::balances(&exact, 3072, 3072, 1);
        rows(&mut v, 128);
        let e = v.try_push([128; 3]).expect_err("Q full");
        assert_eq!(e.error(), ReserveError::Alloc(AllocError::quota_exceeded()));
        assert_eq!(e.into_value(), [128; 3]);
    }
    Fixture::balances(&exact, 0, 0, 0);
    let local = Quota::with_access_limit(&trace, limits, 4096);
    {
        let mut v = Vec::try_with_capacity_in(128, &local).expect("local");
        rows(&mut v, 170);
        assert_eq!((v.requested_bytes(), v.granted_bytes()), (3072, 4096));
        assert_eq!(local.stats().live_accessible_bytes(), 4096);
        assert_eq!(
            v.try_push([170; 3]).expect_err("Q full").error(),
            ReserveError::Alloc(AllocError::quota_exceeded())
        );
    }
    let q = Fixture::root(&trace, limits, 4096);
    let a = q.lane(1).expect("lane");
    let mut v = Vec::try_with_capacity_in(128, &a).expect("original 128");
    let p = v.as_ptr();
    rows(&mut v, 170);
    assert_eq!(trace.resizes(), 0);
    assert_eq!((v.requested_capacity(), v.usable_capacity()), (128, 170));
    assert_eq!(
        v.allocation_request(),
        Some(Fixture::goal(3072, 3072).request())
    );
    Fixture::balances(&q, 3072, 4096, 1);
    let e = v
        .try_push([170; 3])
        .expect_err("Q full, not physical exhaustion");
    assert_eq!(e.error(), ReserveError::Alloc(AllocError::quota_exceeded()));
    assert_eq!(e.into_value(), [170; 3]);
    assert_eq!(v.as_ptr(), p);
    assert!(v.iter().copied().eq((0..170).map(|i| [i; 3])));
    assert_eq!(trace.resizes(), 0);
    assert_eq!(
        v.allocation_request(),
        Some(Fixture::goal(3072, 3072).request())
    );
    assert_eq!(v.granted_bytes(), 4096);
    Fixture::balances(&q, 3072, 4096, 1);
    drop(v);
    Fixture::balances(&q, 0, 0, 0);
    assert_eq!((trace.live(), trace.mismatches()), (0, 0));
}

#[test]
fn last_physical_buddy_block_rejects_only_after_all_4080_value_bytes() {
    let mut store = Storage::new();
    let mut buddy = store.buddy();
    let background = [(); 15].map(|()| {
        buddy
            .try_allocate(Fixture::goal(4096, 4096))
            .expect("pressure")
    });
    {
        let trace = GrantRecorder::<_, 2>::new(&buddy);
        let q = Fixture::root(&trace, QuotaLimits::new(16384, 2), 16384);
        let mut v = Vec::try_with_capacity_in(128, q.lane(1).expect("lane")).expect("last block");
        rows(&mut v, 170);
        let p = v.as_ptr();
        assert_eq!(trace.resizes(), 0);
        let e = v.try_push([170; 3]).expect_err("physical exhaustion");
        assert_eq!(e.error(), ReserveError::Alloc(AllocError::exhausted()));
        assert_eq!(e.into_value(), [170; 3]);
        assert_eq!((trace.resizes(), trace.generation()), (1, 1));
        assert_eq!(p, v.as_ptr());
        assert_eq!(
            v.allocation_request(),
            Some(Fixture::goal(3072, 3072).request())
        );
        assert!(v.iter().copied().eq((0..170).map(|i| [i; 3])));
        Fixture::balances(&q, 3072, 4096, 1);
        drop(v);
        Fixture::balances(&q, 0, 0, 0);
        assert_eq!((trace.live(), trace.mismatches()), (0, 0));
    }
    for block in background {
        // SAFETY: Each remaining ticket belongs to this Buddy, never to the quota domain.
        unsafe { buddy.release(block) };
    }
    assert_eq!(buddy.try_trim(1), Ok(TrimReport::new(65536, 1)));
}

#[test]
fn two_cross_order_policies_move_the_authorized_tail_not_just_the_request() {
    let mut store = Storage::new();
    let buddy = store.buddy();
    for exact in [true, false] {
        let trace = GrantRecorder::<_, 2>::new(&buddy);
        let q = Fixture::root(&trace, QuotaLimits::new(8192, 1), 8192);
        let mut v = Vec::try_with_capacity_in(128, &q).expect("128 requested");
        rows(&mut v, 170);
        let p = v.as_ptr();
        if exact {
            v.try_reserve_with(1, ReservePolicy::exact())
                .expect("171 exact");
        }
        v.try_push([170; 3]).expect("one new order");
        assert_ne!(v.as_ptr(), p);
        let (r, g) = if exact { (4104, 4104) } else { (6144, 8192) };
        assert_eq!(v.allocation_request(), Some(Fixture::goal(r, r).request()));
        assert_eq!(v.granted_bytes(), g);
        assert!(v.iter().copied().eq((0..171).map(|i| [i; 3])));
        assert_eq!(trace.resizes(), 1);
        Fixture::balances(&q, r, g, 1);
        drop(v);
        Fixture::balances(&q, 0, 0, 0);
        assert_eq!((trace.live(), trace.mismatches()), (0, 0));
    }
}

#[test]
fn existing_sibling_charge_clips_to_150_items_and_insufficient_minimum_skips_buddy() {
    let mut store = Storage::new();
    let buddy = store.buddy();
    let trace = GrantRecorder::<_, 2>::new(&buddy);
    let q = Fixture::root(&trace, QuotaLimits::new(5000, 3), 4096);
    let a = Fixture::issue(&q, Fixture::goal(496, 496));
    let mut v = Vec::try_with_capacity_in(128, q.lane(1).expect("lane")).expect("clipped ceiling");
    assert_eq!((v.granted_bytes(), v.usable_capacity()), (3600, 150));
    Fixture::balances(&q, 3568, 4096, 2);
    rows(&mut v, 150);
    assert_eq!(
        v.try_push([150; 3])
            .expect_err("Q or E too small")
            .into_value(),
        [150; 3]
    );
    assert_eq!(trace.resizes(), 0);
    assert!(v.iter().copied().eq((0..150).map(|i| [i; 3])));
    drop(v);
    drop(a);
    let too_small = Fixture::root(&trace, QuotaLimits::new(4096, 1), 3071);
    trace.inject(GrantFault::Refuse(AllocError::would_block()));
    assert_eq!(
        too_small
            .try_allocate(Fixture::goal(3072, 4096))
            .expect_err("one byte short"),
        AllocError::quota_exceeded()
    );
    assert_eq!(
        too_small
            .try_allocate(Fixture::goal(3071, 3071))
            .expect_err("sentinel was not consumed"),
        AllocError::would_block()
    );
    Fixture::balances(&too_small, 0, 0, 0);
}

#[test]
fn vec_exact_shrink_can_increase_q_decrease_e_without_lending_a_second_block() {
    let mut store = Storage::new();
    let buddy = store.buddy();
    for request_max in [3072, 4080] {
        let trace = GrantRecorder::<_, 1>::new(&buddy);
        let q = Fixture::root(&trace, QuotaLimits::new(request_max, 1), 4096);
        let mut v = Vec::try_with_capacity_in(128, &q).expect("grant");
        rows(&mut v, 169);
        let p = v.as_ptr();
        v.try_reserve_with(
            1,
            ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 1 }),
        )
        .expect("already fits");
        assert_eq!((trace.resizes(), trace.generation()), (0, 1));
        v.try_push([169; 3]).expect("last complete element");
        if request_max == 3072 {
            assert_eq!(
                v.try_shrink_exact(),
                Err(ReserveError::Alloc(AllocError::quota_exceeded()))
            );
            assert_eq!(trace.resizes(), 0);
            Fixture::balances(&q, 3072, 4096, 1);
        } else {
            v.try_shrink_exact().expect("opposite deltas");
            Fixture::balances(&q, 4080, 4080, 1);
            assert_eq!(trace.resizes(), 1);
        }
        assert_eq!(p, v.as_ptr());
        assert!(v.iter().copied().eq((0..170).map(|i| [i; 3])));
        drop(v);
        Fixture::balances(&q, 0, 0, 0);
    }
}

#[test]
fn slab_vec_uses_payload_not_stride_and_exact_only_and_empty_owners_do_not_bypass_e() {
    let mut store = Storage::new();
    let buddy = store.buddy();
    let slab = Slab::try_indexed_in(&buddy, Fixture::slot_size(), Inline::<1>::new())
        .expect("one slab page");
    let trace = GrantRecorder::<_, 2>::new(&slab);
    let limits = QuotaLimits::new(17, 1);
    let q = Fixture::root(&trace, limits, 25);
    let lane = q.lane(1).expect("lane");
    let zero = Vec::<u16, _>::try_with_capacity_in(0, &lane).expect("vacant");
    let mut zst = Vec::<(), _>::try_with_capacity_in(12, &q).expect("logical");
    zst.try_push(()).expect("no ticket");
    assert_eq!(zero.allocation_request(), None);
    assert_eq!(zst.allocation_request(), None);
    assert_eq!(trace.generation(), 0);
    Fixture::balances(&q, 0, 0, 0);
    let default = ShardedQuota::<_, 2>::try_new(&trace, limits, Watermarks::global())
        .expect("exact-only sharded root");
    let local = Quota::with_access_limit(&trace, limits, 25);
    let arms: [(&dyn Release, u8); 2] = [(&default, 17), (&local, 25)];
    for (arm, items) in arms {
        let mut v = Vec::<u8, _>::try_with_capacity_in(17, arm).expect("comparison arm");
        assert_eq!(v.granted_bytes(), usize::from(items));
        for i in 0..items {
            v.try_push(i).expect("covered byte");
        }
        let error = v.try_push(items).expect_err("full Q");
        assert_eq!(
            error.error(),
            ReserveError::Alloc(AllocError::quota_exceeded())
        );
        assert_eq!(error.into_value(), items);
        assert!(v.iter().copied().eq(0..items));
    }
    let mut v = Vec::<u8, _>::try_with_capacity_in(17, &lane).expect("one slot");
    assert_eq!((v.requested_bytes(), v.granted_bytes()), (17, 25));
    let p = v.as_ptr();
    for i in 0u8..25 {
        v.try_push(i).expect("inside slot, not padding");
    }
    let err = v.try_push(25).expect_err("no room");
    assert_eq!(
        err.error(),
        ReserveError::Alloc(AllocError::quota_exceeded())
    );
    assert_eq!(err.into_value(), 25);
    assert_eq!(p, v.as_ptr());
    assert!(v.iter().copied().eq(0..25));
    Fixture::balances(&q, 17, 25, 1);
    drop(v);
    let exact = Vec::<u8, _>::try_with_capacity_in(17, ExactOnly::new(&lane)).expect("exact owner");
    assert_eq!(exact.granted_bytes(), 17);
    Fixture::balances(&q, 17, 17, 1);
    drop(exact);
    Fixture::balances(&q, 0, 0, 0);
    assert_eq!((trace.live(), trace.mismatches()), (0, 0));
}

#[test]
fn slab_slot_reissues_in_place_then_moves_disjoint_ranges_from_the_old_grant() {
    let mut store = Storage::new();
    let buddy = store.buddy();
    let slab = Slab::try_indexed_in(&buddy, Fixture::slot_size(), Inline::<2>::new())
        .expect("two resident pages");
    let trace = GrantRecorder::<_, 2>::new(&slab);
    let q = Fixture::root(&trace, QuotaLimits::new(64, 2), 64);
    let lane = q.lane(1).expect("lane");
    let endpoint: &dyn Release = &lane;
    let mut slot = LiveSlot::new();
    slot.try_allocate_with(endpoint, Fixture::goal(17, 63))
        .expect("live");
    let b = slot.as_record_mut().expect("current");
    let original = b.pointer();
    assert_eq!(b.granted_len(), 25);
    assert!(original.addr().get().is_multiple_of(8));
    // SAFETY: Each write is in the current, exclusive payload; no header or stride padding.
    unsafe { original.as_ptr().write_bytes(0xac, 25) };
    // SAFETY: Identity mapping, including initialized bytes beyond the old request.
    unsafe { q.try_resize(b, Fixture::goal(24, 24), &[Fixture::mark(0, 0, 24)]) }
        .expect("same slot");
    assert_eq!(b.pointer(), original);
    Fixture::balances(&q, 24, 24, 1);
    // SAFETY: Identity mapping is within the new 17-byte minimum.
    unsafe { endpoint.try_resize(b, Fixture::goal(17, 25), &[Fixture::mark(0, 0, 17)]) }
        .expect("reissue");
    assert_eq!(b.pointer(), original);
    Fixture::balances(&q, 17, 25, 1);
    // SAFETY: Initialize the entire new grant for the simultaneous move below.
    for i in 0..25u8 {
        unsafe { b.pointer().as_ptr().add(usize::from(i)).write(i) };
    }
    let invalid = [
        [Fixture::mark(25, 0, 1), Fixture::mark(0, 0, 0)],
        [Fixture::mark(0, 17, 1), Fixture::mark(0, 0, 0)],
        [Fixture::mark(usize::MAX, 0, 2), Fixture::mark(0, 0, 0)],
        [Fixture::mark(0, usize::MAX, 2), Fixture::mark(0, 0, 0)],
        [Fixture::mark(0, 0, 2), Fixture::mark(1, 8, 2)],
        [Fixture::mark(0, 0, 2), Fixture::mark(8, 1, 2)],
        [Fixture::mark(26, 0, 0), Fixture::mark(0, 0, 0)],
        [Fixture::mark(0, 18, 0), Fixture::mark(0, 0, 0)],
    ];
    let calls = trace.resizes();
    for bad in &invalid {
        // SAFETY: Caller owns the current record. Invalid mappings must be rejected before copying.
        assert_eq!(
            unsafe { q.try_resize(b, Fixture::goal(17, 25), bad) },
            Err(AllocError::corrupt_state())
        );
    }
    assert_eq!(trace.resizes(), calls);
    // SAFETY: Still unique; a 26-byte minimum exceeds a slot, and 16-byte alignment is unsupported.
    for unsuitable in [Fixture::goal(26, 32), Fixture::aligned(17, 25, 16)] {
        assert_eq!(
            unsafe { endpoint.try_resize(b, unsuitable, &[]) },
            Err(AllocError::unsupported_layout())
        );
        assert_eq!(b.pointer(), original);
        assert_eq!(b.granted_len(), 25);
        Fixture::balances(&q, 17, 25, 1);
    }
    let mapping = [
        Fixture::mark(17, 0, 8),
        Fixture::mark(0, 8, 8),
        Fixture::mark(25, 17, 0),
    ];
    // SAFETY: Both nonempty sources and destinations are disjoint, within their respective bounds.
    unsafe { q.try_resize(b, Fixture::aligned(17, 25, 4), &mapping) }
        .expect("new slot, new alignment");
    assert_ne!(original, b.pointer());
    assert_eq!(b.request().layout().align(), 4);
    for (i, expected) in (17..25).chain(0..8).enumerate() {
        // SAFETY: The destination's first 16 bytes are initialized by the two source ranges.
        assert_eq!(unsafe { b.pointer().as_ptr().add(i).read() }, expected);
    }
    Fixture::balances(&q, 17, 25, 1);
    // SAFETY: Lane 1 issued the slot; the root consumes that same generation.
    unsafe { q.release_from(&mut slot) };
    assert!(slot.is_empty());
    Fixture::balances(&q, 0, 0, 0);
    assert_eq!((trace.live(), trace.mismatches()), (0, 0));
}

#[test]
fn zeroed_grant_and_trim_share_no_authority_over_a_live_tail() {
    let mut store = Storage::new();
    let slab = Slab::try_indexed_in(store.buddy(), Fixture::slot_size(), Inline::<1>::new())
        .expect("slab");
    let mut q = Fixture::root(slab, QuotaLimits::new(64, 2), 31);
    let exact = q.try_allocate_zeroed(Fixture::goal(17, 17)).expect("exact");
    assert_eq!(exact.granted_len(), 17);
    // SAFETY: Sole current exact allocation.
    unsafe { q.release(exact) };
    let previous = q
        .try_allocate(Fixture::goal(17, 31))
        .expect("dirty the full slot");
    assert_eq!(previous.granted_len(), 25);
    let old = previous.pointer();
    // SAFETY: All 25 bytes belong to this current grant, including its tail.
    unsafe {
        old.as_ptr().write_bytes(0x5e, 25);
        q.release(previous);
    }
    let b = q
        .lane(1)
        .expect("lane")
        .try_allocate_zeroed(Fixture::goal(17, 31))
        .expect("slot");
    assert_eq!(b.granted_len(), 25);
    assert_eq!(b.pointer(), old); // The cleared bytes are from that dirty slot.
    assert_eq!(
        q.try_allocate_zeroed(Fixture::goal(17, 31))
            .expect_err("only six accessible bytes remain"),
        AllocError::quota_exceeded()
    );
    Fixture::balances(&q, 17, 25, 1);
    for i in 0..25 {
        // SAFETY: The whole authorized extent has just been zeroed.
        assert_eq!(unsafe { b.pointer().as_ptr().add(i).read() }, 0);
    }
    // SAFETY: Byte 24 is the last authorized byte of the live, exclusive grant.
    unsafe { b.pointer().as_ptr().add(24).write(0x69) };
    q.reclaim_idle().expect("idle Q only");
    assert_eq!(q.try_trim(usize::MAX), Ok(TrimReport::default()));
    Fixture::balances(&q, 17, 25, 1);
    // SAFETY: Trim cannot retire the grant or invalidate its last byte.
    assert_eq!(unsafe { b.pointer().as_ptr().add(24).read() }, 0x69);
    // SAFETY: Same original grant; no user references remain.
    unsafe { q.release(b) };
    assert_eq!(q.try_trim(usize::MAX), Ok(TrimReport::new(64, 1)));
    Fixture::balances(&q, 0, 0, 0);
}

#[test]
fn independent_in_place_capability_forwards_once_and_preserves_old_data_on_refusal() {
    let model = ModelAllocator::new(ModelConfig {
        region_bytes: 64,
        max_alignment: 16,
        max_metadata_records: 2,
    })
    .expect("fixed model");
    let q = Fixture::root(model, QuotaLimits::new(64, 2), 64);
    let lane = q.lane(1).expect("lane");
    let mut b = lane
        .try_allocate(Fixture::goal(8, 32))
        .expect("minimum returned");
    let blocker = q
        .try_allocate(Fixture::goal(8, 8))
        .expect("adjacent extent");
    let ptr = b.pointer();
    // SAFETY: Sole owner; no overlapping views; independent in-place capability is provided by the model.
    unsafe {
        ptr.as_ptr().add(7).write(42);
        assert_eq!(
            q.try_resize_in_place(&mut b, Fixture::goal(16, 32)),
            Err(AllocError::exhausted())
        );
        assert_eq!(b.pointer(), ptr);
        assert_eq!(b.request(), Fixture::goal(8, 8).request());
        assert_eq!(b.granted_len(), 8);
        assert_eq!(b.pointer().as_ptr().add(7).read(), 42);
        Fixture::balances(&q, 16, 16, 2);
        lane.release(blocker);
        lane.try_resize_in_place(&mut b, Fixture::goal(16, 32))
            .expect("now fits in place");
        assert_eq!(b.pointer(), ptr);
        assert_eq!(b.pointer().as_ptr().add(7).read(), 42);
        assert_eq!(b.granted_len(), 16);
        Fixture::balances(&q, 16, 16, 1);
        q.release(b);
    }
    Fixture::balances(&q, 0, 0, 0);
}
