//! AX-1005: exercise real grants through the public facade, never infer
//! ownership or liveness by inspecting an arbitrary address.
#![cfg(all(
    feature = "buddy",
    feature = "buffer",
    feature = "slab",
    feature = "vec",
    feature = "quota"
))]

use core::{
    alloc::Layout,
    cell::Cell,
    mem::{MaybeUninit, forget, size_of},
    ptr::NonNull,
};
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx::{
    buddy::{Buddy, BuddyOptions, Geometry, Inline64K},
    buffer::BufferSource,
    core::{
        AllocError, AllocGoal, AllocRequest, Allocate, Domain, Endpoint, LiveBlock, LiveSlot,
        OwnedBlock, RawBuffer, Release, ReserveError, ResizeRange, Trim, TrimReport,
        validate_resize_ranges,
    },
    quota::{Book, BudgetLimits, Overlap, Quota, QuotaLimits, QuotaStats},
    slab::{Inline, Slab, SlabOptions},
    vec::{
        ExactOnly, ExchangeError, ExchangeSide, GrantPolicy, Growth, MapBuildError, ReservePolicy,
        Vec,
    },
};
use allocx_testkit::{GrantFault, GrantRecorder};

#[cfg(feature = "classes")]
use allocx::classes::{SizeClass, SizeClasses};

#[cfg(feature = "route")]
use allocx::route::{ByLayout, LayoutBounds};

#[cfg(feature = "shard-owner-table")]
use allocx::shard::Bucket;

#[cfg(feature = "sharded-pools")]
use allocx::shard::FixedPools;

#[cfg(feature = "sharded-allocator")]
use allocx::shard::{FixedHome, ProbePolicy, ShardedAllocator, Window};

#[cfg(feature = "slab-window")]
use allocx::slab::WindowSlab;

#[cfg(feature = "stats")]
use allocx::stats::Stats;

#[cfg(feature = "atomic-stats")]
use allocx::stats::{AtomicStats, PeakMode};

#[cfg(feature = "sync")]
use allocx::sync::SpinLock;

#[cfg(feature = "blocking-mutex")]
use allocx::sync::{AllocMutex, FairAllocMutex};

#[cfg(all(feature = "inspect-ext", feature = "diagnostic-events"))]
use allocx::{
    core::{
        Inspect, InspectOutput,
        diagnostics::{DiagnosticRequest, Reading},
    },
    slab::diag::{REQUESTED, WASTE},
};

#[repr(align(65536))]
struct Storage([MaybeUninit<u8>; 65536]);

impl Storage {
    fn new() -> Self {
        Self([MaybeUninit::uninit(); 65536])
    }

    fn buddy(&mut self) -> Buddy<BufferSource<'_>, Inline64K> {
        let options = BuddyOptions {
            root_order: 16,
            min_order: 4,
        };
        let geometry = Geometry::try_new(options, 1).expect("one root");
        Buddy::try_new_in(BufferSource::new(&mut self.0), geometry, Inline64K::new())
            .expect("64 KiB")
    }
}

fn slot() -> SlabOptions {
    SlabOptions {
        slot_size: 25,
        slot_align: 8,
        slab_size: 64,
    }
}

fn request(n: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(n, 8).expect("layout")).expect("nonempty")
}

fn row_request(count: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::array::<[u64; 3]>(count).expect("rows")).expect("nonempty")
}

fn goal(n: usize, limit: usize) -> AllocGoal {
    AllocGoal::try_new(request(n), limit).expect("ceiling")
}

fn issue<A: Release>(a: A, n: usize, limit: usize) -> OwnedBlock<A> {
    OwnedBlock::try_new_in(goal(n, limit), a).unwrap_or_else(|(e, _)| panic!("issue failed: {e}"))
}

fn segment(source_offset: usize, destination_offset: usize, len: usize) -> ResizeRange {
    ResizeRange {
        source_offset,
        destination_offset,
        len,
    }
}

#[test]
fn goal_and_authority_boundaries() {
    assert!(AllocRequest::try_new(Layout::new::<()>()).is_err());
    assert!(AllocGoal::try_new(request(17), 16).is_err());
    assert!(AllocGoal::try_new(request(17), usize::MAX).is_err());
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    assert!(Vec::<u64, _>::try_with_capacity_in(usize::MAX, &buddy).is_err());
    assert!(
        Vec::<u64, _>::try_with_capacity_with_policy_in(
            2,
            &buddy,
            ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 15 })
        )
        .is_err()
    );
    let aligned =
        AllocRequest::try_new(Layout::from_size_align(2, 2048).expect("aligned")).expect("tiny");
    let mut high = OwnedBlock::try_new_in(AllocGoal::try_new(aligned, 4096).expect("goal"), &buddy)
        .unwrap_or_else(|_| panic!("block"));
    assert_eq!(high.granted_len(), 2048);
    assert!(high.pointer().addr().get().is_multiple_of(2048));
    high.bytes_mut()[2047].write(42);
    assert_eq!(
        high.try_resize_prefix(goal(1, 4), 2),
        Err(AllocError::corrupt_state())
    );
    // SAFETY: The old grant and its initialized last byte survived refusal.
    assert_eq!(unsafe { high.bytes_mut()[2047].assume_init() }, 42);
    drop(high);
    let ledger = GrantRecorder::<_, 1>::new(&buddy);
    let exact = issue(&ledger, 17, 17);
    assert!(ledger.recognizes(exact.pointer(), request(17), 17));
    assert_eq!(ledger.last_goal(), Some(request(17).exact()));
    assert!(!ledger.recognizes(exact.pointer(), request(17), 18));
    drop(exact);
    assert_eq!((ledger.live(), ledger.mismatches()), (0, 0));
}

#[test]
fn mapped_sources_may_use_slack_but_destinations_must_fit_the_minimum() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let slab = Slab::try_indexed_in(&buddy, slot(), Inline::<2>::new()).expect("two pages");
    let mut block = issue(&slab, 17, 128);
    assert_eq!(block.granted_len(), 25);
    for (i, byte) in block.bytes_mut().iter_mut().enumerate() {
        byte.write(i as u8);
    }
    // SAFETY: Take sole responsibility and retain the issuing slab borrow.
    let mut current = block.into_raw_parts().1;
    let next = goal(17, 25);
    for invalid in [
        segment(26, 0, 0),
        segment(0, 18, 0),
        segment(17, 0, 9),
        segment(0, 10, 8),
        segment(usize::MAX, 0, 2),
        segment(0, usize::MAX, 2),
    ] {
        assert!(validate_resize_ranges(&current, next, &[invalid]).is_err());
    }
    for invalid in [segment(3, 7, 4), segment(7, 3, 4)] {
        assert!(validate_resize_ranges(&current, next, &[segment(0, 0, 4), invalid]).is_err());
    }
    let ranges = [segment(17, 0, 8), segment(0, 8, 8), segment(25, 17, 0)];
    validate_resize_ranges(&current, next, &ranges).expect("source grant, destination request");
    let old = current.pointer();
    // SAFETY: Valid simultaneous transfer of disjoint u8 values, no live views.
    unsafe { slab.try_resize(&mut current, next, &ranges) }.expect("second slot");
    assert_ne!(old, current.pointer());
    for (i, n) in (17..25).chain(0..8).enumerate() {
        // SAFETY: The ranges initialized exactly the first 16 bytes.
        assert_eq!(unsafe { current.pointer().as_ptr().add(i).read() }, n);
    }
    // SAFETY: Retire the unique replacement, no outstanding views.
    unsafe { slab.release(current) };
}

#[test]
fn full_root_fits_170_values_without_a_resize_then_refuses_without_truncation() {
    let mut memory = Storage::new();
    let mut buddy = memory.buddy();
    let mut background = [const { None }; 15];
    for p in &mut background {
        *p = Some(buddy.try_allocate(request(4096).exact()).expect("pressure"));
    }
    let trace = GrantRecorder::<_, 2>::new(&buddy);
    let mut v = Vec::try_with_capacity_in(128, &trace).expect("last block");
    assert_eq!(v.requested_capacity(), 128);
    assert_eq!(v.allocation_request(), Some(row_request(128)));
    assert_eq!((v.granted_bytes(), v.usable_capacity()), (4096, 170));
    for n in 0..170u64 {
        v.try_push([n; 3]).expect("fits");
    }
    let address = v.as_ptr();
    assert_eq!(trace.resizes(), 0);
    let e = v.try_push([170; 3]).expect_err("full root");
    assert_eq!(e.error(), ReserveError::Alloc(AllocError::exhausted()));
    assert_eq!(e.into_value(), [170; 3]);
    assert_eq!(trace.resizes(), 1);
    assert_eq!(address, v.as_ptr());
    assert_eq!(v.allocation_request(), Some(row_request(128)));
    assert!(v.iter().copied().eq((0..170u64).map(|n| [n; 3])));
    v[169] = [999; 3];
    drop(v);
    assert_eq!((trace.live(), trace.mismatches()), (0, 0));
    for p in background.into_iter().flatten() {
        // SAFETY: Each untouched allocation is returned exactly once.
        unsafe { buddy.release(p) };
    }
    assert_eq!(buddy.try_trim(1), Ok(TrimReport::new(65536, 1)));
}

#[test]
fn all_4080_live_bytes_survive_exact_and_geometric_cross_order_growth() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    for exact in [true, false] {
        let mut v = Vec::try_with_capacity_in(128, &buddy).expect("start");
        for n in 0..170u64 {
            v.try_push([n; 3]).expect("push");
        }
        let old = v.as_ptr();
        if exact {
            v.try_reserve_with(1, ReservePolicy::exact())
                .expect("171 exact");
        }
        v.try_push([170; 3]).expect("cross order");
        assert_ne!(v.as_ptr(), old);
        assert_eq!(v.requested_capacity(), if exact { 171 } else { 256 });
        assert_eq!(v.granted_bytes(), if exact { 4104 } else { 8192 });
        assert!(v.iter().copied().eq((0..171u64).map(|n| [n; 3])));
        v.try_shrink_exact().expect("shrink");
        assert_eq!((v.granted_bytes(), v.usable_capacity()), (4104, 171));
    }
    assert_eq!(buddy.live_blocks(), 0);
    assert_eq!(
        size_of::<Vec<u64, &dyn Release>>(),
        size_of::<RawBuffer<u64, &dyn Release>>() + size_of::<usize>()
    );
}

#[cfg(all(feature = "inspect-ext", feature = "diagnostic-events"))]
fn check_slot(a: &impl Inspect, requested: usize) {
    let mut nodes = [None];
    let mut fields = [None; 2];
    let defs = [WASTE, REQUESTED];
    let mut output = InspectOutput::with_diagnostics(
        &mut nodes,
        &mut [],
        &mut fields,
        DiagnosticRequest::selected(&defs),
    )
    .expect("details");
    output.capture(a);
    let readings = output.diagnostics();
    assert_eq!(
        readings[0].expect("waste").value,
        Reading::Exact(if requested == 0 { 0 } else { 32 - requested })
    );
    assert_eq!(
        readings[1].expect("requested").value,
        Reading::Exact(requested)
    );
}

#[test]
fn a_live_grant_protects_its_whole_root_or_page_during_trim() {
    fn observe(endpoint: &mut impl Trim, granted: usize, retired: usize) {
        // SAFETY: Retain this endpoint and the sole grant across maintenance.
        let current = endpoint.try_allocate(goal(17, 32)).expect("grant");
        assert_eq!(current.granted_len(), granted);
        // SAFETY: The final byte is in the grant, outside the exact request.
        let tail = unsafe { current.pointer().as_ptr().add(granted - 1) };
        // SAFETY: Sole storage access. No derived reference survives trim.
        unsafe { tail.write(0xa7) };
        assert_eq!(endpoint.try_trim(usize::MAX), Ok(TrimReport::default()));
        // SAFETY: Trim cannot retire a live grant or invalidate its pointer.
        assert_eq!(unsafe { tail.read() }, 0xa7);
        // SAFETY: The issuing endpoint takes back its one current receipt.
        unsafe { endpoint.release(current) };
        assert_eq!(
            endpoint.try_trim(usize::MAX),
            Ok(TrimReport::new(retired, 1))
        );
    }

    let mut memory = Storage::new();
    let mut buddy = memory.buddy();
    observe(&mut buddy, 32, 65536);
    let mut slab = Slab::try_indexed_in(&buddy, slot(), Inline::<1>::new()).expect("page");
    observe(&mut slab, 25, 64);
}

#[test]
fn slab_renews_exact_request_without_lending_stride_padding() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let mut slab = Slab::try_indexed_in(&buddy, slot(), Inline::<1>::new()).expect("one page");
    let q = Quota::with_access_limit(&slab, QuotaLimits::new(24, 1), 25);
    let mut b = issue(&q, 17, 90);
    let p = b.pointer();
    assert_eq!(b.granted_len(), 25);
    for n in b.bytes_mut() {
        n.write(7);
    }
    #[cfg(all(feature = "inspect-ext", feature = "diagnostic-events"))]
    check_slot(&slab, 17);
    assert_eq!(q.stats().live_accessible_bytes(), 25);
    assert_eq!(
        b.try_resize_prefix(goal(25, 25), 25),
        Err(AllocError::quota_exceeded())
    );
    b.try_resize_prefix(goal(24, 31), 24).expect("retain 24");
    assert_eq!(p, b.pointer());
    assert_eq!(q.stats().live_requested_bytes(), 24);
    assert_eq!(q.stats().live_accessible_bytes(), 25);
    #[cfg(all(feature = "inspect-ext", feature = "diagnostic-events"))]
    check_slot(&slab, 24);
    b.try_resize_prefix(goal(17, 25), 17).expect("same E");
    b.try_resize_prefix(goal(24, 24), 17)
        .expect("increase Q, decrease E");
    assert_eq!(q.stats().live_requested_bytes(), 24);
    assert_eq!(q.stats().live_accessible_bytes(), 24);
    b.try_resize_prefix(goal(17, 25), 17)
        .expect("decrease Q, increase E");
    assert_eq!(q.stats().live_requested_bytes(), 17);
    assert_eq!(q.stats().live_accessible_bytes(), 25);
    drop(b);
    assert_eq!(q.stats(), QuotaStats::default());
    #[cfg(all(feature = "inspect-ext", feature = "diagnostic-events"))]
    check_slot(&slab, 0);
    assert_eq!(slab.try_trim(1), Ok(TrimReport::new(64, 1)));
}

#[cfg(feature = "slab-window")]
#[test]
fn window_slab_has_the_same_payload_bound() {
    let mut memory = Storage::new();
    let base = memory.0.as_ptr().addr();
    let slab = WindowSlab::try_in_window(
        BufferSource::new(&mut memory.0),
        base,
        slot(),
        Inline::<1>::new(),
    )
    .expect("window");
    let mut b = issue(&slab, 17, 32);
    assert_eq!(b.granted_len(), 25);
    b.bytes_mut()[24].write(23);
    b.try_resize_prefix(goal(25, 32), 25).expect("same slot");
    // SAFETY: The last byte was initialized and retained.
    assert_eq!(unsafe { b.bytes_mut()[24].assume_init() }, 23);
    assert_eq!(
        b.try_resize_prefix(goal(26, 32), 25),
        Err(AllocError::unsupported_layout())
    );
}

#[test]
fn quota_bounds_both_goal_policies_and_settles_actual_not_maximum() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let plain = Quota::new(&buddy, QuotaLimits::new(64, 3));
    assert_eq!(issue(&plain, 17, 64).granted_len(), 17);
    let q = Quota::with_access_limit(&buddy, QuotaLimits::new(64, 3), 52);
    let a = issue(&q, 17, 52);
    assert_eq!(a.granted_len(), 32);
    let mut b = issue(&q, 17, 52);
    assert_eq!(b.granted_len(), 20);
    assert_eq!(
        q.try_allocate(request(1).exact())
            .expect_err("operation must reject this request"),
        AllocError::quota_exceeded()
    );
    assert_eq!(
        b.try_resize_prefix(goal(21, 25), 0),
        Err(AllocError::quota_exceeded())
    );
    drop(a);
    let mut p = q.try_allocate(request(32).exact()).expect("ordinary funds");
    // SAFETY: Sole exact ordinary pointer with no initialized values.
    assert_eq!(
        unsafe { q.try_resize(&mut p, request(33).exact(), &[]) },
        Err(AllocError::quota_exceeded())
    );
    // SAFETY: Refusal did not consume the original ordinary receipt.
    unsafe { q.release(p) };
    b.try_resize_prefix(goal(21, 32), 0).expect("same order");
    assert_eq!(q.stats().live_accessible_bytes(), 32);
    drop(b);
    assert_eq!(q.stats(), QuotaStats::default());
}

#[test]
fn admission_rolls_back_on_refusal_and_precommit_unwind() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let trace = GrantRecorder::<_, 1>::new(&buddy);
    let q = Quota::with_access_limit(&trace, QuotaLimits::new(64, 1), 64);
    let fail = GrantFault::Callback(|| panic!("before callback"));
    trace.inject(fail);
    assert!(catch_unwind(AssertUnwindSafe(|| issue(&q, 17, 32))).is_err());
    assert_eq!(q.stats(), QuotaStats::default());
    let mut b = issue(&q, 17, 25);
    b.bytes_mut()[24].write(123);
    let before = q.stats();
    trace.inject(fail);
    assert!(catch_unwind(AssertUnwindSafe(|| b.try_resize_prefix(goal(63, 64), 25))).is_err());
    trace.inject(GrantFault::Refuse(AllocError::unsupported_layout()));
    assert_eq!(
        b.try_resize_prefix(goal(63, 64), 25),
        Err(AllocError::unsupported_layout())
    );
    assert_eq!(trace.resizes(), 2);
    assert_eq!(q.stats(), before);
    assert!(trace.recognizes(b.pointer(), request(17), 25));
    // SAFETY: Both failures preserved the last initialized byte.
    assert_eq!(unsafe { b.bytes_mut()[24].assume_init() }, 123);
    b.try_resize_prefix(goal(63, 64), 25)
        .expect("all reservations rolled back");
    drop(b);
    assert_eq!((trace.live(), trace.mismatches()), (0, 0));
    assert_eq!(q.stats(), QuotaStats::default());
}

#[test]
fn reusable_slot_rolls_back_access_reservations_on_fallback_refuse_or_unwind() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    // The recorder deliberately has only the value entry points. Quota forwards
    // through the default slot adapter and must not leak a pending reservation.
    let upstream = GrantRecorder::<_, 1>::new(&buddy);
    let quota = Quota::with_access_limit(&upstream, QuotaLimits::new(64, 1), 32);
    let grant = goal(17, 32);
    let mut slot = LiveSlot::new();

    upstream.inject(GrantFault::Refuse(AllocError::unsupported_layout()));
    assert_eq!(
        slot.try_allocate_with(&quota, grant),
        Err(AllocError::unsupported_layout())
    );
    assert!(slot.is_empty());
    assert_eq!(quota.stats(), QuotaStats::default());

    upstream.inject(GrantFault::Callback(|| {
        panic!("injected before allocation")
    }));
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _ = slot.try_allocate_with(&quota, grant);
        }))
        .is_err()
    );
    assert!(slot.as_record().is_none());
    assert_eq!(quota.stats(), QuotaStats::default());
    assert_eq!(upstream.live(), 0);

    slot.try_allocate_with(&quota, grant)
        .expect("full budget recovered");
    let record = slot.as_record().expect("live");
    assert_eq!(record.granted_len(), 32);
    assert!(upstream.recognizes(record.pointer(), request(17), 32));
    // SAFETY: This is the current record from this quota, with no live values.
    unsafe { quota.release_from(&mut slot) };
    assert!(slot.is_empty());
    assert_eq!((upstream.live(), upstream.mismatches()), (0, 0));
    assert_eq!(quota.stats(), QuotaStats::default());
}

#[cfg(feature = "stats")]
#[test]
fn direct_quota_and_stats_slots_bill_actual_grants_once() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let quota = Quota::with_access_limit(&buddy, QuotaLimits::new(64, 3), 52);
    let stats = Stats::with_access_tracking(&quota);
    let endpoint: &dyn Release = &stats;
    let mut a = LiveSlot::new();
    let mut b = LiveSlot::new();
    let mut c = LiveSlot::new();

    a.try_allocate_with(endpoint, goal(17, 52))
        .expect("first grant");
    b.try_allocate_with(endpoint, goal(17, 52))
        .expect("capped second grant");
    assert_eq!(a.as_record().expect("first").granted_len(), 32);
    assert_eq!(b.as_record().expect("second").granted_len(), 20);
    assert_eq!(quota.stats().live_requested_bytes(), 34);
    assert_eq!(quota.stats().live_accessible_bytes(), 52);
    assert_eq!(stats.access_snapshot().live_bytes, Some(52));
    assert_eq!(stats.access_snapshot().slack_bytes, Some(18));
    assert_eq!(
        c.try_allocate_with(endpoint, request(1).exact()),
        Err(AllocError::quota_exceeded())
    );
    assert!(c.is_empty());

    // SAFETY: The original dyn endpoint receives its own live slot.
    unsafe { endpoint.release_from(&mut a) };
    assert!(a.is_empty());
    assert_eq!(quota.stats().live_accessible_bytes(), 20);
    assert_eq!(stats.access_snapshot().live_bytes, Some(20));
    a.try_allocate_with(endpoint, request(17).exact())
        .expect("reuse");
    assert_eq!(a.as_record().expect("exact").granted_len(), 17);
    assert_eq!(stats.access_snapshot().live_bytes, Some(37));
    // SAFETY: Both slots are current records from endpoint; neither owns values.
    unsafe {
        endpoint.release_from(&mut b);
        endpoint.release_from(&mut a);
    }
    assert_eq!(quota.stats(), QuotaStats::default());
    assert_eq!(stats.access_snapshot().live_bytes, Some(0));
    assert_eq!(stats.access_snapshot().peak_bytes, Some(52));
    assert_eq!(buddy.live_blocks(), 0);
}

#[test]
fn overlap_and_transient_charge_request_and_respect_stack_order() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    for (peak, scratch) in [(40, 24), (41, 23), (41, 24)] {
        let book = Book::<1>::new(
            BudgetLimits::unlimited()
                .with_overlap(peak, 2)
                .with_transient(scratch),
        );
        let endpoint = Overlap::new(&buddy, book.bind::<Endpoint>().expect("port"));
        let q = Quota::with_access_limit(endpoint, QuotaLimits::new(24, 1), 32);
        let mut b = issue(&q, 17, 32);
        let old = b.pointer();
        let result = b.try_resize_prefix(goal(24, 32), 24);
        if peak == 41 && scratch == 24 {
            result.expect("net Q, full O and S");
            assert_ne!(old, b.pointer());
            assert_eq!(book.snapshot().overlap().peak_charged, 41);
        } else {
            assert_eq!(result, Err(AllocError::quota_exceeded()));
            assert_eq!(old, b.pointer());
        }
        assert_eq!(book.snapshot().transient().held, 0);
        assert_eq!(book.snapshot().overlap().held, b.request().layout().size());
        drop(b);
        assert_eq!(book.snapshot().overlap().held, 0);
    }
    let q = Quota::with_access_limit(&buddy, QuotaLimits::new(50, 2), 63);
    let book = Book::<1>::new(BudgetLimits::unlimited());
    let both = Overlap::new(&q, book.bind::<Endpoint>().expect("port"));
    let mut b = issue(&both, 17, 32);
    assert_eq!(
        b.try_resize_prefix(goal(32, 32), 17),
        Err(AllocError::quota_exceeded())
    );
    assert_eq!(q.stats().live_accessible_bytes(), 32);
    drop(b);
    assert_eq!(q.stats(), QuotaStats::default());
}

#[derive(Debug)]
#[repr(align(64))]
struct Count<'a>(&'a Cell<usize>, bool);

impl Drop for Count<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
        assert!(!self.1, "drop once");
    }
}

#[test]
fn typed_transfer_never_destroys_slack_or_retries_a_panicking_value() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let drops = Cell::new(0);
    let domain = Domain::new(&buddy);
    let mut v = Vec::try_with_capacity_in(5, domain.handle()).expect("8 slots");
    for _ in 0..9 {
        v.try_push(Count(&drops, false)).expect("move across order");
    }
    let mut it = v.into_iter();
    drop(it.next());
    drop(it.next_back());
    drop(it);
    assert_eq!(drops.get(), 9);
    let mut v = Vec::new_in(domain.handle());
    v.try_push(Count(&drops, true)).expect("one value");
    assert!(catch_unwind(AssertUnwindSafe(|| drop(v))).is_err());
    assert_eq!(drops.get(), 10);
    assert_eq!(buddy.live_blocks(), 0);
    let mut v = Vec::try_from_iter_in(0u8..20, &buddy).unwrap_or_else(|_| panic!("build"));
    forget(v.try_drain(2..5).expect("retired tail"));
    assert_eq!(v.len(), 17);
    let mut exact = v
        .try_clone_in(ExactOnly::new(&buddy))
        .expect("exact target");
    assert_eq!(exact.usable_capacity(), 17);
    let copy = v.try_clone_in(&buddy).expect("grant");
    assert_eq!(copy.usable_capacity(), 32);
    v.try_exchange_range(2..5, &mut exact)
        .expect("exchange values only");
    assert_eq!((v.len(), exact.len()), (31, 3));
}

#[test]
fn zero_size_and_failed_stream_keep_ownership() {
    use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    static DROPS: AtomicUsize = AtomicUsize::new(0);
    #[derive(Debug)]
    struct Zst;
    impl Drop for Zst {
        fn drop(&mut self) {
            DROPS.fetch_add(1, Relaxed);
        }
    }
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let mut z = Vec::new_in(&buddy);
    for _ in 0..5 {
        z.try_push(Zst).expect("logical only");
    }
    assert_eq!(z.allocation_request(), None);
    assert_eq!((z.requested_capacity(), z.requested_bytes()), (0, 0));
    assert_eq!(z.spare_capacity(), usize::MAX - 5);
    assert_eq!(z.usable_capacity(), usize::MAX);
    assert_eq!(z.granted_bytes(), 0);
    assert_eq!(buddy.live_blocks(), 0);
    drop(z);
    assert_eq!(DROPS.load(Relaxed), 5);
    let q = Quota::with_access_limit(&buddy, QuotaLimits::new(4, 1), 5);
    let error = Vec::try_from_iter_in((0u8..8).filter(|_| true), &q)
        .err()
        .expect("quota");
    let mut parts = error.into_parts();
    assert_eq!(parts.partial.as_slice(), &[0, 1, 2, 3, 4]);
    assert_eq!(parts.failed, Some(5));
    assert_eq!(parts.remaining.next(), Some(6));
    drop(parts);
    assert_eq!(q.stats(), QuotaStats::default());
}

#[cfg(feature = "sharded-allocator")]
#[test]
fn original_window_proof_is_request_only() {
    let mut memory = Storage::new();
    let base = memory.0.as_ptr().addr();
    let buddy = memory.buddy();
    // SAFETY: Only one endpoint, exactly confined to the whole slice.
    let root = unsafe {
        ShardedAllocator::try_windows(
            [&buddy],
            [Window::new(base, 65536)],
            FixedHome::default(),
            ProbePolicy::OnlyHome,
        )
    }
    .unwrap_or_else(|_| panic!("window"));
    assert_eq!(issue(&root, 17, 32).granted_len(), 17);
    assert_eq!(buddy.live_blocks(), 0);
}

#[cfg(feature = "sharded-pools")]
#[test]
fn granted_vec_through_quota_and_locked_shards_uses_the_actual_owner() {
    use std::thread;

    let mut bytes = vec![MaybeUninit::uninit(); 3 * 65536];
    let root = FixedPools::<2>::try_buddy(
        &mut bytes,
        FixedHome::default(),
        ProbePolicy::ProbeExhausted { attempts: 2 },
    )
    .expect("pools");
    let home_block = issue(&root, 65536, 65536);
    let q = Quota::with_access_limit(&root, QuotaLimits::new(3072, 1), 4096);
    let mut v = Vec::try_with_capacity_in(128, &q).expect("shard one");
    for n in 0..170u64 {
        v.try_push([n; 3]).expect("tail");
    }
    let window = root.window(1).expect("actual shard");
    assert!((window.start()..window.start() + window.bytes()).contains(&v.as_ptr().addr()));
    assert_eq!(q.stats().live_accessible_bytes(), 4096);
    assert_eq!(q.stats().live_requested_bytes(), 3072);
    assert_eq!(
        v.try_reserve_with(1, ReservePolicy::exact()),
        Err(ReserveError::Alloc(AllocError::quota_exceeded()))
    );
    drop(v);
    assert_eq!(q.stats(), QuotaStats::default());
    let lane = root.lane(0).expect("lane");
    let migrated = issue(&lane, 17, 32);
    assert_eq!(migrated.granted_len(), 32);
    drop(home_block);
    thread::scope(|scope| {
        scope
            .spawn(move || drop(migrated))
            .join()
            .expect("cross-thread release");
    });
    let all = issue(root.lane(1).expect("lane"), 65536, 65536);
    assert_eq!(all.pointer().addr().get(), window.start());
}

#[cfg(feature = "shard-owner-table")]
#[test]
fn full_bucket_rejects_replacement_and_rolls_back_the_second_grant() {
    use allocx::core::Metadata;

    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let trace = GrantRecorder::<_, 3>::new(&buddy);
    let mut buckets = [Bucket::<1>::new()];
    let bytes = size_of::<Bucket<1>>();
    let book = Book::<1>::new(BudgetLimits::unlimited().with_metadata(bytes));
    let port = book.bind::<Metadata>().expect("metadata port");
    {
        // SAFETY: Disjoint, exclusively held directory. A single endpoint
        // issues all payloads from a separate fixed slice and never reenters.
        let root = unsafe {
            ShardedAllocator::try_budgeted_table(
                [&trace],
                &mut buckets,
                FixedHome::default(),
                ProbePolicy::OnlyHome,
                &port,
            )
        }
        .unwrap_or_else(|_| panic!("table"));
        assert_eq!(book.snapshot().metadata().held, bytes);
        let mut b = issue(&root, 17, 32);
        b.bytes_mut()[31].write(41);
        let old = b.pointer();
        assert_eq!(
            b.try_resize_prefix(goal(35, 64), 32),
            Err(AllocError::metadata_exhausted())
        );
        assert_eq!(b.pointer(), old);
        // SAFETY: The entire grant remained live and untouched.
        assert_eq!(unsafe { b.bytes_mut()[31].assume_init() }, 41);
        assert_eq!(trace.live(), 1);
        assert!(trace.recognizes(old, request(17), 32));
        drop(b);
        let next = issue(&root, 17, 17);
        assert!(trace.recognizes(next.pointer(), request(17), 17));
    }
    assert_eq!(book.snapshot().metadata().held, 0);
    assert_eq!((trace.live(), trace.mismatches()), (0, 0));
}

#[cfg(all(feature = "shard-owner-table", feature = "blocking-mutex", not(miri)))]
#[test]
fn concurrent_publication_and_reuse_preserve_complete_records() {
    use std::thread;

    let mut a = Storage::new();
    let mut b = Storage::new();
    let mut buckets = [Bucket::<16>::new()];
    // SAFETY: Two disjoint buffers, immutable locks and no lock cycles.
    let root = unsafe {
        ShardedAllocator::try_table(
            [AllocMutex::new(a.buddy()), AllocMutex::new(b.buddy())],
            &mut buckets,
            FixedHome::default(),
            ProbePolicy::OnlyHome,
        )
    }
    .unwrap_or_else(|_| panic!("table"));
    thread::scope(|scope| {
        for id in 0..4 {
            let first = root.lane(id % 2).expect("first");
            let other = root.lane((id + 1) % 2).expect("other");
            scope.spawn(move || {
                for n in 0..400 {
                    let mut block = issue(&first, 17, 32);
                    block.bytes_mut()[31].write(n as u8);
                    // SAFETY: Both lanes share the root. No views survive;
                    // transfer complete ownership to the other lane.
                    let mut raw = block.into_raw_parts().1;
                    // SAFETY: Retain the whole old authorized prefix.
                    unsafe { other.try_resize(&mut raw, goal(33, 64), &[segment(0, 0, 32)]) }
                        .expect("move");
                    // SAFETY: Position 31 was initialized and preserved.
                    assert_eq!(unsafe { raw.pointer().as_ptr().add(31).read() }, n as u8);
                    // SAFETY: Same live domain, no outstanding references.
                    unsafe { first.release(raw) };
                }
            });
        }
    });
    for id in 0..2 {
        drop(issue(root.lane(id).expect("lane"), 65536, 65536));
    }
}

#[cfg(feature = "stats")]
#[test]
fn local_access_diagnostics_exclude_replacement_double_counting() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    // Request-only observation must not truncate an explicit goal.
    let direct = Stats::new(&buddy);
    let granted = issue(&direct, 17, 32);
    assert_eq!(granted.granted_len(), 32);
    drop(granted);
    let stats = Stats::with_access_tracking(&buddy);
    let ordinary = stats.try_allocate(request(7).exact()).expect("ordinary");
    let mut b = issue(&stats, 17, 32);
    let info = stats.access_snapshot();
    assert_eq!(info.live_bytes, Some(39));
    assert_eq!(info.slack_bytes, Some(15));
    b.try_resize_prefix(goal(36, 64), 32).expect("replacement");
    assert_eq!(stats.access_snapshot().peak_bytes, Some(71));
    drop(b);
    // SAFETY: Exact ordinary owner unchanged.
    unsafe { stats.release(ordinary) };
    assert_eq!(stats.access_snapshot().live_bytes, Some(0));
}

#[cfg(feature = "atomic-stats")]
#[test]
fn atomic_access_aggregates_across_lanes_with_optional_peak() {
    for mode in [PeakMode::Off, PeakMode::Exact] {
        let mut memory = Storage::new();
        let buddy = memory.buddy();
        let stats = AtomicStats::<_, 2>::try_new(&buddy, mode).unwrap_or_else(|_| panic!("lanes"));
        let a = stats.lane(1).expect("lane");
        let block = issue(&a, 17, 32);
        // SAFETY: Cross-lane operations on one endpoint. No views remain.
        let mut current = block.into_raw_parts().1;
        // SAFETY: The root owns the same endpoint as lane 1.
        unsafe { stats.try_resize(&mut current, goal(18, 24), &[]) }.expect("renew");
        let s = stats.try_snapshot().expect("quiet");
        assert_eq!(s.stats().live_requested_bytes(), Some(18));
        let access = s.access_snapshot();
        assert_eq!(access.live_bytes, Some(24));
        assert_eq!(access.slack_bytes, Some(6));
        assert_eq!(access.peak_bytes, (mode == PeakMode::Exact).then_some(32));
        // SAFETY: The same complete record may be returned on lane zero.
        unsafe { stats.release(current) };
        assert_eq!(
            stats
                .try_snapshot()
                .expect("quiet")
                .access_snapshot()
                .live_bytes,
            Some(0)
        );
    }
}

#[cfg(feature = "route")]
#[test]
fn layout_rules_choose_by_request_even_when_the_grant_straddles_the_rule() {
    let mut first = Storage::new();
    let mut second = Storage::new();
    let a = first.buddy();
    let b = second.buddy();
    // SAFETY: Disjoint complete domains for both ordinary and grant owners.
    let route = unsafe { ByLayout::new(&a, LayoutBounds::try_new(24, 8).expect("rule"), &b) };
    let mut block = issue(&route, 17, 32);
    assert_eq!(block.granted_len(), 32);
    let old = block.pointer();
    block
        .try_resize_prefix(goal(24, 32), 24)
        .expect("same route");
    assert_eq!(block.pointer(), old);
    assert_eq!((a.live_blocks(), b.live_blocks()), (1, 0));
    block
        .try_resize_prefix(goal(25, 32), 25)
        .expect("other route");
    assert_eq!((a.live_blocks(), b.live_blocks()), (0, 1));
    drop(block);
    assert_eq!(b.live_blocks(), 0);
}

#[cfg(feature = "classes")]
#[test]
fn class_switch_retains_the_complete_mapped_prefix() {
    let mut first = Storage::new();
    let mut second = Storage::new();
    let mut a = first.buddy();
    let mut b = second.buddy();
    let classes = [SizeClass {
        slot_size: 24,
        slot_align: 8,
        allocator: &mut a,
    }];
    // SAFETY: Simultaneously live ranges are in separate exclusive slices.
    let router = unsafe { SizeClasses::try_new(classes, &mut b) }.expect("table");
    let mut block = issue(&router, 17, 32);
    let p = block.pointer();
    block.bytes_mut()[24].write(97);
    block
        .try_resize_prefix(goal(25, 32), 25)
        .expect("change class");
    assert_ne!(block.pointer(), p);
    // SAFETY: Initialized old tail byte was retained.
    assert_eq!(unsafe { block.bytes_mut()[24].assume_init() }, 97);
}

#[cfg(feature = "sync")]
#[test]
fn locked_endpoints_keep_their_receipts_without_holding_a_guard() {
    let mut memory = Storage::new();
    let buddy = SpinLock::new(memory.buddy());
    let mut a = issue(&buddy, 17, 32);
    let _b = issue(&buddy, 17, 25);
    a.try_resize_prefix(goal(21, 32), 17).expect("renew");
    #[cfg(feature = "blocking-mutex")]
    {
        let first = AllocMutex::new(&buddy);
        let second = FairAllocMutex::new(&buddy);
        let mut c = issue(&first, 17, 64);
        let mut d = issue(&second, 17, 64);
        c.try_resize_prefix(goal(33, 64), 28).expect("locked move");
        d.try_resize_prefix(goal(20, 32), 20)
            .expect("locked renewal");
    }
}

#[test]
fn dyn_endpoints_issue_one_record_and_zero_all_authorized_bytes() {
    let mut storage = Storage::new();
    let buddy = storage.buddy();
    let issue: &dyn Allocate = &buddy;
    let retire: &dyn Release = &buddy;
    let minimum = request(17);
    let mut exact = issue.try_allocate_zeroed(minimum.exact()).expect("exact");
    assert_eq!(exact.granted_len(), 17);
    // SAFETY: These bytes were initialized; the current owner uniquely holds
    // the receipt and requests no value transfer.
    unsafe {
        for i in 0..17 {
            assert_eq!(exact.pointer().add(i).read(), 0);
        }
        retire
            .try_resize(&mut exact, minimum.with_ceiling(18).expect("limit"), &[])
            .expect("renew");
    }
    assert_eq!(exact.granted_len(), 18);
    let expanded = exact.try_into_exact().expect_err("no truncation");
    assert_eq!(expanded.granted_len(), 18);
    // SAFETY: The same issuer, without a concurrent view or live value.
    unsafe { retire.release(expanded) };
    let max = minimum.with_ceiling(isize::MAX as usize).expect("maximum");
    let mut full = retire.try_allocate_zeroed(max).expect("full");
    assert_eq!(full.granted_len(), 32);
    // SAFETY: The authorized tail was zeroed as well. Renewing discards it.
    unsafe {
        for i in 0..32 {
            assert_eq!(full.pointer().add(i).read(), 0);
        }
        retire
            .try_resize(&mut full, minimum.exact(), &[])
            .expect("shrink");
    }
    let exact = full.try_into_exact().expect("renewed");
    assert_eq!(exact.request(), minimum);
    // SAFETY: No ownership or layout change during compression.
    unsafe { retire.release(exact.into_live()) };
}

#[test]
fn exact_only_vec_uses_only_exact_issuance_on_every_growth() {
    let mut storage = Storage::new();
    let buddy = storage.buddy();
    let ledger = GrantRecorder::<_, 1>::new(&buddy);
    let mut v = Vec::<[u64; 3], _>::new_in(ExactOnly::new(&ledger));
    let mut generation = 0;
    for i in 0..257 {
        v.try_push([i; 3]).expect("growth");
        let issued = ledger.last_goal().expect("issued");
        assert_eq!(issued, issued.request().exact());
        assert_eq!(issued.ceiling(), v.usable_capacity() * 24);
        assert_eq!(v.granted_bytes(), issued.ceiling());
        assert!(ledger.recognizes(
            NonNull::new(v.as_ptr().cast_mut().cast::<u8>()).expect("live"),
            issued.request(),
            issued.ceiling()
        ));
        if generation != ledger.generation() {
            assert_eq!(generation + 1, ledger.generation());
            generation += 1;
        }
    }
    assert!(generation > 1);
    drop(v);
    assert_eq!((ledger.live(), ledger.mismatches()), (0, 0));
}

struct EnterOnResize<'a, A> {
    inner: &'a A,
    hook: &'a Cell<Option<&'a dyn Fn()>>,
}

// SAFETY: Issuance and retirement use the same embedded endpoint. The
// optional callback runs at most once before changing the old receipt.
unsafe impl<A: Release> Allocate for EnterOnResize<'_, A> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.inner.try_allocate(goal)
    }
}

// SAFETY: Neither publication nor ownership transfer precedes the hook.
unsafe impl<A: Release> Release for EnterOnResize<'_, A> {
    unsafe fn release(&self, block: LiveBlock) {
        // SAFETY: Same issuer and sole current owner.
        unsafe { self.inner.release(block) };
    }

    unsafe fn try_resize(
        &self,
        block: &mut LiveBlock,
        next: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_resize_ranges(block, next, ranges)?;
        if let Some(hook) = self.hook.take() {
            hook();
            return Err(AllocError::exhausted());
        }
        // SAFETY: One caller, unchanged complete mapping and domain.
        unsafe { self.inner.try_resize(block, next, ranges) }
    }
}

#[test]
fn old_access_charge_is_not_refunded_early_and_nested_success_survives_refusal() {
    let mut storage = Storage::new();
    let buddy = storage.buddy();
    let hook = Cell::new(None);
    let nested = Cell::new(None);
    let q = Quota::with_access_limit(
        EnterOnResize {
            inner: &buddy,
            hook: &hook,
        },
        QuotaLimits::new(96, 2),
        64,
    );
    let mut owner = issue(&q, 17, 32);
    owner.bytes_mut()[31].write(41);
    let callback = || {
        // The outer request asks for fewer accessible bytes (25 rather than
        // 32). Its old 32-byte authority is still active during the callback.
        assert_eq!(
            q.try_allocate(request(33).exact())
                .expect_err("old charge remains"),
            AllocError::quota_exceeded()
        );
        let t = q.try_allocate(goal(17, 64)).expect("available excess");
        assert_eq!(t.granted_len(), 32);
        nested.set(Some(t));
    };
    hook.set(Some(&callback));
    assert_eq!(
        owner.try_resize_prefix(goal(24, 25), 17),
        Err(AllocError::exhausted())
    );
    assert_eq!(owner.granted_len(), 32);
    // SAFETY: The outer transaction refused; its initialized tail is unchanged.
    assert_eq!(unsafe { owner.bytes_mut()[31].assume_init() }, 41);
    assert_eq!(q.stats().live_accessible_bytes(), 64);
    assert_eq!(q.stats().live_requested_bytes(), 34);
    // SAFETY: The nested call fully committed an unrelated allocation.
    unsafe { q.release(nested.take().expect("committed nested receipt")) };
    owner
        .try_resize_prefix(goal(24, 25), 17)
        .expect("grow Q, shrink E");
    assert_eq!(q.stats().live_accessible_bytes(), 25);
    assert_eq!(q.stats().live_requested_bytes(), 24);
    owner
        .try_resize_prefix(goal(17, 32), 17)
        .expect("shrink Q, grow E");
    assert_eq!(q.stats().live_accessible_bytes(), 32);
    assert_eq!(q.stats().live_requested_bytes(), 17);
    drop(owner);
    assert_eq!(q.stats(), QuotaStats::default());
}

#[test]
fn reserve_preflights_geometry_then_the_ceiling_and_never_revokes_a_fitting_grant() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let trace = GrantRecorder::<_, 1>::new(&buddy);
    let mut v = Vec::<u64, _>::try_with_capacity_in(8, &trace).expect("eight slots");
    v.try_extend_from_slice(&[3; 8]).expect("fill");
    let bounded = GrantPolicy::Bounded { max_bytes: 96 };
    let ptr = v.as_ptr();
    let generation = trace.generation();
    trace.inject(GrantFault::Refuse(AllocError::would_block()));
    assert_eq!(
        v.try_reserve_with(1, ReservePolicy::new(Growth::Doubling, bounded)),
        Err(ReserveError::GrantCeilingTooSmall {
            requested_bytes: 128,
            max_bytes: 96
        })
    );
    assert_eq!(trace.resizes(), 0);
    assert_eq!(trace.generation(), generation);
    assert_eq!(v.as_ptr(), ptr);
    let minimal = ReservePolicy::new(Growth::Minimum, bounded);
    // The pending failure survived local preflight and is consumed by just one real operation.
    assert_eq!(
        v.try_reserve_with(1, minimal),
        Err(ReserveError::Alloc(AllocError::would_block()))
    );
    assert_eq!(v.as_slice(), &[3; 8]);
    v.try_reserve_with(1, minimal)
        .expect("nine requested, twelve usable");
    assert_eq!((v.requested_capacity(), v.usable_capacity()), (9, 12));
    assert_eq!(v.spare_capacity(), 4);
    let generation = trace.generation();
    v.try_reserve_with(4, ReservePolicy::exact())
        .expect("already fits");
    v.try_reserve_with(
        4,
        ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 0 }),
    )
    .expect("an existing grant isn't re-issued");
    assert_eq!(trace.generation(), generation);
    assert_eq!(v.granted_bytes(), 96);
    assert_eq!(
        v.try_reserve_with(usize::MAX, minimal),
        Err(ReserveError::CapacityOverflow)
    );
    assert_eq!(trace.resizes(), 2);
    drop(v);
    assert_eq!((trace.live(), trace.mismatches()), (0, 0));
}

#[test]
fn exact_shrink_can_grow_the_request_while_reducing_the_grant() {
    for request_limit in [3072, 4080] {
        let mut memory = Storage::new();
        let buddy = memory.buddy();
        let q = Quota::with_access_limit(&buddy, QuotaLimits::new(request_limit, 1), 4096);
        let trace = GrantRecorder::<_, 1>::new(&q);
        let mut v = Vec::try_with_capacity_in(128, &trace).expect("4096-byte grant");
        for i in 0..170u64 {
            v.try_push([i; 3]).expect("use the full grant");
        }
        let old_pointer = v.as_ptr();
        assert_eq!(v.spare_capacity(), 0); // Sixteen trailing bytes are not an element.
        v.try_shrink_request().expect("does not increase r");
        assert_eq!(trace.resizes(), 0);
        let result = v.try_shrink_exact();
        if request_limit == 3072 {
            assert_eq!(
                result,
                Err(ReserveError::Alloc(AllocError::quota_exceeded()))
            );
            assert_eq!(v.as_ptr(), old_pointer);
            assert_eq!((v.requested_bytes(), v.granted_bytes()), (3072, 4096));
        } else {
            result.expect("Q can now cover 170 full values");
            assert_eq!((v.requested_bytes(), v.granted_bytes()), (4080, 4080));
            v.try_shrink_exact().expect("entire receipt already exact");
        }
        assert_eq!(trace.resizes(), 1);
        assert_eq!(q.stats().live_requested_bytes(), v.requested_bytes());
        assert_eq!(q.stats().live_accessible_bytes(), v.granted_bytes());
        assert!(v.iter().copied().eq((0..170).map(|i| [i; 3])));
        drop(v);
        assert_eq!(q.stats(), QuotaStats::default());
        assert_eq!((trace.live(), trace.mismatches()), (0, 0));
    }
}

#[test]
fn smaller_request_keeps_excess_capped_and_empty_shrink_retires_it() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let trace = GrantRecorder::<_, 1>::new(&buddy);
    let mut v = Vec::<[u64; 3], _>::try_with_capacity_with_policy_in(
        128,
        &trace,
        ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 3851 }),
    )
    .expect("odd authorization");
    v.try_extend_from_slice(&[[41; 3]; 100])
        .expect("one prefix");
    let pointer = v.as_ptr();
    trace.inject(GrantFault::Callback(|| panic!("before renewal")));
    assert!(catch_unwind(AssertUnwindSafe(|| v.try_shrink_request())).is_err());
    assert_eq!(v.as_ptr(), pointer);
    assert_eq!((v.requested_bytes(), v.granted_bytes()), (3072, 3851));
    v.try_shrink_request()
        .expect("smaller request with the original ceiling");
    assert_eq!(
        trace.last_goal(),
        Some(AllocGoal::try_new(row_request(100), 3851).expect("ceiling"))
    );
    assert_eq!((v.requested_bytes(), v.granted_bytes()), (2400, 3851));
    assert_eq!(v.as_slice(), &[[41; 3]; 100]);
    v.clear();
    assert_eq!(v.allocation_request(), Some(row_request(100)));
    v.try_shrink_request()
        .expect("retire original request and grant");
    assert_eq!(v.allocation_request(), None);
    assert_eq!((v.usable_capacity(), v.spare_capacity()), (0, 0));
    assert_eq!((trace.live(), trace.mismatches()), (0, 0));
}

#[test]
fn whole_owner_conversion_requires_an_exact_record_not_an_exact_live_prefix() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let trace = GrantRecorder::<_, 2>::new(&buddy);
    let v = Vec::<u64, _>::try_with_capacity_in(3, &trace).expect("four usable");
    let address = v.as_ptr();
    let mut v = match v.try_into_exact_only() {
        Err(v) => v,
        Ok(_) => panic!("empty prefix still has excess"),
    };
    v.try_push(91).expect("one initialized");
    let mut v = match v.try_into_exact_only() {
        Err(v) => v,
        Ok(_) => panic!("unused excess cannot be erased"),
    };
    assert_eq!(v.as_ptr(), address);
    assert_eq!(trace.generation(), 1);
    v.try_shrink_exact()
        .expect("reissue before changing the owner");
    let address = v.as_ptr();
    let generation = trace.generation();
    let v = v
        .try_into_exact_only()
        .unwrap_or_else(|_| panic!("exact receipt"));
    let v = Vec::from_prefix(v.into_prefix());
    let mut v = v.into_unrestricted();
    assert_eq!(v.as_ptr(), address);
    assert_eq!(v.as_slice(), &[91]);
    assert_eq!(trace.generation(), generation);
    v.try_shrink_exact().expect("exact already");
    assert_eq!(trace.generation(), generation);
    drop(v);
    let empty = Vec::<u64, _>::new_in(&trace);
    drop(
        empty
            .try_into_exact_only()
            .unwrap_or_else(|_| panic!("vacant")),
    );
    assert_eq!((trace.live(), trace.mismatches()), (0, 0));
}

#[test]
fn mixed_policy_exchange_failure_keeps_both_records_and_callback_clone_reserves_first() {
    let mut first = Storage::new();
    let mut second = Storage::new();
    let a = GrantRecorder::<_, 2>::new(first.buddy());
    let b = GrantRecorder::<_, 2>::new(second.buddy());
    let mut left = Vec::<u8, _>::try_with_capacity_with_policy_in(5, &a, ReservePolicy::exact())
        .expect("five exact");
    let mut right = Vec::<u8, _>::try_with_capacity_in(6, &b).expect("six requested, more granted");
    left.try_extend_from_slice(b"abcde").expect("five");
    right.try_extend_from_slice(b"123456").expect("six");
    let pointers = (left.as_ptr(), right.as_ptr());
    let deny = ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 7 });
    assert_eq!(
        left.try_exchange_range_with(1..2, &mut right, deny),
        Err(ExchangeError::Reserve {
            side: ExchangeSide::Destination,
            cause: ReserveError::GrantCeilingTooSmall {
                requested_bytes: 10,
                max_bytes: 7
            }
        })
    );
    assert_eq!(pointers, (left.as_ptr(), right.as_ptr()));
    assert_eq!(
        (left.as_slice(), right.as_slice()),
        (&b"abcde"[..], &b"123456"[..])
    );
    assert_eq!((a.resizes(), b.resizes()), (0, 0));
    let calls = Cell::new(0);
    let clone = left.try_map_with_policy_in(
        &b,
        ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 4 }),
        |value| {
            calls.set(calls.get() + 1);
            Ok::<_, ()>(*value)
        },
    );
    assert!(matches!(
        clone,
        Err(MapBuildError::Reserve(ReserveError::GrantCeilingTooSmall {
            requested_bytes: 5,
            max_bytes: 4
        }))
    ));
    assert_eq!(calls.get(), 0);
    let before = b.generation();
    let mapped = right
        .try_map_in(&b, |v| Ok::<_, ()>(u32::from(*v)))
        .expect("fresh typed grant");
    assert_eq!(mapped.len(), right.len());
    assert_eq!(mapped.requested_bytes(), right.len() * size_of::<u32>());
    assert!(mapped.granted_bytes() >= mapped.requested_bytes());
    assert_eq!(b.generation(), before + 1);
    assert_eq!(b.resizes(), 0);
    assert_eq!(mapped[0], u32::from(b'1'));
    drop(mapped);
    left.try_exchange_range(1..2, &mut right)
        .expect("one issuer may grow");
    assert_eq!(
        (left.as_slice(), right.as_slice()),
        (&b"a123456cde"[..], &b"b"[..])
    );
    assert_eq!((a.resizes(), b.resizes()), (1, 0));
    let fresh = right
        .try_clone_with_policy_in(&a, ReservePolicy::grow())
        .expect("fresh from len=1");
    assert_eq!(fresh.requested_capacity(), 4);
    assert_eq!(fresh.as_slice(), b"b");
    drop((left, right));
    drop(fresh);
    assert_eq!((a.live(), b.live()), (0, 0));
    assert_eq!((a.mismatches(), b.mismatches()), (0, 0));
}
