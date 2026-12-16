use core::{
    alloc::Layout,
    mem::{forget, size_of},
    num::NonZeroUsize,
    ptr::NonNull,
};
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx_core::{
    AllocError, AllocRequest, Allocate, BudgetAxis, BudgetCharge, BudgetCut, BudgetError,
    BudgetHold, BudgetPort, Endpoint, InPlaceResize, InspectOutput, Lease, Metadata, Page, Rebuild,
    Release, ResizeRange, Vm,
};
use allocx_quota::{Book, BudgetLimits, NoStageResize, Overlap, Quota, RequestedBudget};
use allocx_testkit::{FaultInjectingAllocator, ModelAllocator, ModelConfig};

fn request(bytes: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(bytes, 8).expect("layout")).expect("nonzero")
}

fn model() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 512,
        max_alignment: 64,
        max_metadata_records: 8,
    })
    .expect("model")
}

#[test]
fn enumerate_tiny_interleavings_against_an_independent_owner_model() {
    for bytes in 0..=8 {
        for blocks in 0..=3 {
            let book = Book::<2>::new(BudgetLimits::unlimited().with_overlap(bytes, blocks));
            let left = book.bind::<Endpoint>().expect("slot");
            let right = book.bind::<Endpoint>().expect("slot");
            for a in 1..=4 {
                for b in 1..=4 {
                    let ca = BudgetCharge::overlap(a, 1);
                    let cb = BudgetCharge::overlap(b, 1);
                    let first = left.try_hold(ca);
                    let accepted_a = bytes >= a && blocks > 0;
                    assert_eq!(first.is_ok(), accepted_a);
                    let held = usize::from(accepted_a) * a;
                    let second = right.try_hold(cb);
                    let accepted_b = bytes >= held + b && blocks > usize::from(accepted_a);
                    assert_eq!(second.is_ok(), accepted_b);
                    let pending = held + usize::from(accepted_b) * b;
                    assert_eq!(book.snapshot().overlap().pending, pending);
                    if let Ok(second) = second {
                        second.commit(cb);
                        let state = book.snapshot();
                        assert_eq!(state.overlap().held, b);
                        assert_eq!(state.overlap().charged, pending);
                        assert_eq!(state.blocks().charged, 1 + usize::from(accepted_a));
                        // SAFETY: This test returns the second synthetic holding once.
                        unsafe { right.release(cb) };
                    }
                    drop(first);
                    let state = book.snapshot();
                    assert_eq!(state.overlap().charged, 0);
                    assert_eq!(state.blocks().charged, 0);
                    assert!(state.overlap().peak_charged <= bytes);
                    assert!(state.blocks().peak_charged <= blocks);
                    assert!(!state.corrupt());
                }
            }
        }
    }
}

#[test]
fn atomic_multidimensional_rejection_and_overflow_do_not_inflate_success_peak() {
    let book = Book::<1>::new(BudgetLimits::unlimited().with_metadata(10));
    let p = book.bind::<Rebuild>().expect("slot");
    let room = BudgetCharge::rebuild(usize::MAX, 10);
    assert_eq!(room.checked_add(BudgetCharge::transient(1)), None);
    assert_eq!(
        BudgetCharge::metadata(4).checked_add(BudgetCharge::metadata(6)),
        Some(BudgetCharge::metadata(10))
    );
    let first = p.try_hold(room).expect("full width");
    assert_eq!(
        p.try_hold(BudgetCharge::rebuild(1, 1))
            .expect_err("no extra"),
        BudgetError::Limit {
            cut: BudgetCut::Rebuild,
            axis: BudgetAxis::Transient,
            requested: 1,
            available: 0,
        }
    );
    let state = book.snapshot();
    assert!(state.transient().attempted_overflow && state.counters_saturated());
    assert_eq!(state.transient().peak_held, 0);
    assert_eq!(state.transient().peak_charged, usize::MAX);
    first.commit(BudgetCharge::metadata(10));
    assert_eq!(
        p.try_hold(BudgetCharge::rebuild(7, 1))
            .expect_err("M shortage"),
        BudgetError::Limit {
            cut: BudgetCut::Rebuild,
            axis: BudgetAxis::Metadata,
            requested: 1,
            available: 0,
        }
    );
    assert_eq!(book.snapshot().transient().charged, 0);
    // SAFETY: The operation retired its one remaining metadata allocation.
    unsafe { p.release(BudgetCharge::metadata(10)) };
}

#[test]
fn generation_slot_bounds_and_debt_are_not_allocator_identity() {
    let book = Book::<1>::new(BudgetLimits::unlimited());
    let p = book.bind::<Lease>().expect("slot");
    assert!(matches!(
        book.bind::<Metadata>(),
        Err(BudgetError::MetadataExhausted)
    ));
    assert!(matches!(
        p.try_hold(BudgetCharge::vm(1, 0, 0)),
        Err(BudgetError::UnsupportedCoverage)
    ));
    let generation = p.generation();
    drop(p);
    assert!(matches!(
        book.bind::<Page>(),
        Err(BudgetError::UnsupportedCoverage)
    ));
    let p = book.bind::<Lease>().expect("same cut");
    assert_ne!(p.generation(), generation);
    forget(p.try_hold(BudgetCharge::storage(50, 0)).expect("debt"));
    drop(p);
    assert_eq!(book.snapshot().retained().pending, 50);
    assert!(matches!(
        book.bind::<Lease>(),
        Err(BudgetError::MetadataExhausted)
    ));
    book.stop_admission();
    assert!(!book.is_drained());
}

#[test]
fn invalid_settlement_isolated_and_existing_releases_still_work() {
    let book = Book::<2>::new(BudgetLimits::unlimited());
    let p = book.bind::<Metadata>().expect("slot");
    let good = book.bind::<Metadata>().expect("slot");
    let amount = BudgetCharge::metadata(8);
    good.try_hold(amount).expect("reserve").commit(amount);
    p.try_hold(amount).expect("reserve").settle(amount, amount);
    assert!(book.snapshot().corrupt());
    assert_eq!(book.snapshot().metadata().uncertain, 8);
    assert!(matches!(
        good.try_hold(amount),
        Err(BudgetError::CorruptState)
    ));
    // SAFETY: The other owner still holds its own exact 8 bytes.
    unsafe { good.release(amount) };
    assert_eq!(book.snapshot().metadata().charged, 8);
    let mut nodes = [None; 8];
    let mut counters = [None; 80];
    let mut out = InspectOutput::new(&mut nodes, &mut counters).expect("buffer");
    assert_eq!(out.capture(&book).nodes_written(), 1);
    assert_eq!(out.counter(0).expect("availability").value(), 0);
}

#[test]
fn static_binding_close_and_quarantine_are_explicit() {
    let size = size_of::<Book<1>>();
    assert!(
        Book::<1>::try_new_accounted(BudgetLimits::unlimited().with_metadata(size - 1)).is_err()
    );
    let book = Book::<1>::try_new_accounted(BudgetLimits::unlimited().with_metadata(size))
        .expect("bootstrap");
    let p = book.bind::<Vm>().expect("slot");
    let total = BudgetCharge::vm(0, 12, 0);
    let page = BudgetCharge::vm(0, 4, 0);
    p.try_hold(total).expect("admitted").settle(page, page);
    assert_eq!(book.snapshot().committed().charged, 8);
    let mut attempt = p.try_hold(page).expect("last attempt");
    attempt.mark_started();
    book.stop_admission();
    drop(attempt);
    assert!(matches!(p.try_hold(page), Err(BudgetError::Closed)));
    assert_eq!(book.snapshot().committed().uncertain, 8);
    assert!(!book.is_drained());
    // SAFETY: Model one unproven discard, then confirmed repair, then close.
    unsafe {
        p.quarantine(page);
        p.resolve(page, true);
        p.release(page);
        p.resolve(BudgetCharge::vm(0, 8, 0), false);
    }
    assert_eq!(book.snapshot().metadata().held, size);
    assert!(book.is_drained());
    let mut nodes = [None; 2];
    let mut counters = [None; 2];
    let mut out = InspectOutput::new(&mut nodes, &mut counters).expect("buffers");
    let report = out.capture(&book);
    assert!(report.nodes_truncated() && report.counters_truncated());
}

#[test]
fn moving_growing_shrinking_and_same_size_reorders_always_cover_both_blocks() {
    for (before, after) in [(64, 96), (96, 64), (64, 64)] {
        for cap in [before + after - 1, before + after, before + after + 1] {
            for blocks in [1, 2] {
                for stage in [after - 1, after, after + 1] {
                    let limits = BudgetLimits::unlimited()
                        .with_overlap(cap, blocks)
                        .with_transient(stage);
                    let book = Book::<1>::new(limits);
                    let alloc = Overlap::new(model(), book.bind::<Endpoint>().expect("slot"));
                    let q = Quota::new(alloc, RequestedBudget::new(before.max(after), 1));
                    let old = request(before);
                    let new = request(after);
                    let ptr = q.try_allocate(old).expect("old");
                    let ranges = [
                        ResizeRange {
                            source_offset: 0,
                            destination_offset: 1,
                            len: 1,
                        },
                        ResizeRange {
                            source_offset: 1,
                            destination_offset: 0,
                            len: 1,
                        },
                        ResizeRange {
                            source_offset: before,
                            destination_offset: after,
                            len: 0,
                        },
                    ];
                    // SAFETY: Two initialized bytes exchanged in distinct ranges.
                    let result = unsafe {
                        ptr.write(17);
                        ptr.add(1).write(29);
                        q.try_resize(ptr, old, new, &ranges)
                    };
                    if cap >= before + after && blocks == 2 && stage >= after {
                        let moved = result.expect("fits");
                        assert_eq!(q.stats().live_requested_bytes(), after);
                        let final_state = book.snapshot();
                        assert_eq!(final_state.overlap().peak_held, before + after);
                        assert_eq!(final_state.blocks().peak_charged, 2);
                        assert_eq!(final_state.transient().peak_charged, after);
                        // SAFETY: Successful move published two initialized bytes.
                        unsafe {
                            assert_eq!(moved.read(), 29);
                            assert_eq!(moved.add(1).read(), 17);
                            q.release(moved, new);
                        }
                    } else {
                        assert_eq!(result, Err(AllocError::quota_exceeded()));
                        assert_eq!(book.snapshot().overlap().held, before);
                        assert_eq!(q.stats().live_requested_bytes(), before);
                        // SAFETY: A failed move preserves the original initialized bytes.
                        unsafe {
                            assert_eq!(ptr.read(), 17);
                            assert_eq!(ptr.add(1).read(), 29);
                            q.release(ptr, old);
                        }
                    }
                    assert_eq!(book.snapshot().overlap().charged, 0);
                    assert_eq!(book.snapshot().transient().charged, 0);
                }
            }
        }
    }
}

#[test]
fn explicit_helper_does_not_infer_a_transaction_and_rejects_invalid_ranges_first() {
    let book = Book::<1>::new(
        BudgetLimits::unlimited()
            .with_overlap(160, 2)
            .with_transient(0),
    );
    let leaf = FaultInjectingAllocator::new(model(), None);
    let a = Overlap::new(&leaf, book.bind::<Endpoint>().expect("slot"));
    let old = request(64);
    let new = request(96);
    let ptr = a.try_allocate(old).expect("old");
    let invalid = [ResizeRange {
        source_offset: usize::MAX,
        destination_offset: 1,
        len: 2,
    }];
    // SAFETY: Helper checks invalid arithmetic; no typed value is transferred.
    assert_eq!(
        unsafe { a.try_resize_via_allocate_copy_release(ptr, old, new, &invalid) },
        Err(AllocError::corrupt_state())
    );
    assert_eq!(leaf.requests_seen(), 1);
    // SAFETY: Unique live owner, no surviving payload.
    assert_eq!(
        unsafe { a.try_resize(ptr, old, new, &[]) },
        Err(AllocError::quota_exceeded())
    );
    // SAFETY: Same request after refusal. The helper exposes two ordinary allocations.
    let moved =
        unsafe { a.try_resize_via_allocate_copy_release(ptr, old, new, &[]) }.expect("O only");
    assert_eq!(book.snapshot().overlap().peak_charged, 160);
    // SAFETY: Return the published replacement.
    unsafe { a.release(moved, new) };
}

#[test]
fn downstream_error_preserves_old_and_only_successful_allocations_raise_held_peak() {
    let book = Book::<1>::new(BudgetLimits::unlimited());
    let leaf = FaultInjectingAllocator::new(model(), NonZeroUsize::new(2));
    let a = Overlap::new(leaf, book.bind::<Endpoint>().expect("slot"));
    let old = request(64);
    let ptr = a.try_allocate(old).expect("old");
    // SAFETY: No typed payload must survive the move.
    assert_eq!(
        unsafe { a.try_resize(ptr, old, request(96), &[]) },
        Err(AllocError::exhausted())
    );
    let state = book.snapshot();
    assert_eq!(state.overlap().peak_held, 64);
    assert_eq!(state.overlap().peak_charged, 160);
    assert_eq!(state.transient().charged, 0);
    // SAFETY: Original pointer is still live.
    unsafe { a.release(ptr, old) };
    let p = book.bind::<Endpoint>();
    assert!(matches!(p, Err(BudgetError::MetadataExhausted)));
    drop(a);
    let p = book.bind::<Endpoint>().expect("cleanly reusable");
    let unwind = catch_unwind(AssertUnwindSafe(|| {
        let _hold = p
            .try_hold(BudgetCharge::overlap(91, 1))
            .expect("reservation");
        panic!("injected before ownership transfer");
    }));
    assert!(unwind.is_err());
    assert_eq!(book.snapshot().overlap().charged, 0);
}

struct Prefix(ModelAllocator);

// SAFETY: Transparent model allocator forwarding.
unsafe impl Allocate for Prefix {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.0.try_allocate(request)
    }
}

// SAFETY: Same unique block and original request.
unsafe impl Release for Prefix {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        unsafe { self.0.release(ptr, request) }
    }
}

// SAFETY: Only the testkit's in-place operation is used.
unsafe impl InPlaceResize for Prefix {
    unsafe fn try_resize_in_place(
        &self,
        ptr: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<(), AllocError> {
        unsafe { self.0.try_resize_in_place(ptr, old, new) }
    }
}

// SAFETY: The model checks its fixed record array and updates the existing
// request without acquiring any temporary storage.
unsafe impl NoStageResize for Prefix {}

#[test]
fn proven_prefix_only_changes_the_delta_even_if_moving_is_disabled() {
    let book = Book::<1>::new(
        BudgetLimits::unlimited()
            .with_overlap(96, 1)
            .with_transient(0),
    );
    let a = Overlap::new(Prefix(model()), book.bind::<Endpoint>().expect("slot"));
    let old = request(64);
    let new = request(96);
    let ptr = a.try_allocate(old).expect("old");
    // SAFETY: Same address, live owner, uninitialized suffix.
    unsafe {
        ptr.write(13);
        a.try_resize_in_place(ptr, old, new).expect("fits delta");
        assert_eq!(ptr.read(), 13);
        assert!(a.try_resize_in_place(ptr, new, request(97)).is_err());
        a.try_resize_in_place(ptr, new, old).expect("shrink");
        a.release(ptr, old);
    }
    let state = book.snapshot();
    assert_eq!(state.overlap().peak_held, 96);
    assert_eq!(state.blocks().peak_held, 1);
    assert_eq!(state.transient().peak_charged, 0);
    assert_eq!(state.overlap().held, 0);
}

#[test]
fn seven_snapshot_dimensions_match_the_inspect_order_and_stay_frozen() {
    let limits = BudgetLimits::unlimited()
        .with_overlap(19, 2)
        .with_transient(31)
        .with_retained(43)
        .with_metadata(59)
        .with_committed(61)
        .with_reservation(73);
    let book = Book::<1>::new(limits);
    let snapshot = book.snapshot();
    book.stop_admission();
    assert!(!snapshot.stopped());
    assert!(book.snapshot().stopped());
    assert!(!snapshot.corrupt());
    assert!(!snapshot.counters_saturated());
    assert_eq!(snapshot.sequence(), 0);
    assert_eq!(snapshot.bootstrap_bytes(), 0);
    let named = [
        snapshot.overlap(),
        snapshot.blocks(),
        snapshot.transient(),
        snapshot.retained(),
        snapshot.metadata(),
        snapshot.committed(),
        snapshot.reservation(),
    ];
    let expected = [
        ("overlap_bytes", 19),
        ("overlap_blocks", 2),
        ("transient_bytes", 31),
        ("retained_bytes", 43),
        ("metadata_bytes", 59),
        ("committed_bytes", 61),
        ("reservation_bytes", 73),
    ];
    let mut nodes = [None; 8];
    let mut counters = [None; 68];
    let mut out = InspectOutput::new(&mut nodes, &mut counters).expect("buffers");
    let report = out.capture(&snapshot);
    assert!(!report.nodes_truncated() && !report.counters_truncated());
    for (i, (name, limit)) in expected.into_iter().enumerate() {
        assert_eq!(named[i], snapshot.axis(BudgetAxis::ALL[i]));
        assert_eq!(named[i].limit, limit);
        let node = out.nodes()[i + 1].expect("axis node");
        assert_eq!(node.component(), name);
        assert_eq!(node.instance_index(), Some(i));
        let counter = out
            .counters()
            .iter()
            .flatten()
            .find(|c| c.node().as_usize() == i + 1 && c.name() == "limit")
            .expect("axis limit");
        assert_eq!(counter.value(), limit);
    }
}
