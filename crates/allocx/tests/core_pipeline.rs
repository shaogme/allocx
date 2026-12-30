//! The three capabilities stay separate even when used on one complete endpoint.
#![cfg(all(feature = "interop", feature = "quota", feature = "slab"))]

use std::alloc::{Layout, System};

use allocx::{
    core::{
        AllocError, AllocRequest, Allocate, BudgetCharge, BudgetPort, Domain, Endpoint, Metadata,
        Release, SettlementOutcome, prove_same_domain,
    },
    interop::FromAllocator,
    quota::{Book, BudgetLimits, Overlap},
    slab::{Inline, Slab, SlabOptions},
};

enum Reader {}

enum Writer {}

#[test]
fn frozen_book_allows_same_domain_retirement_without_confusing_request_and_grant() {
    let book = Book::<2>::new(BudgetLimits::unlimited().with_overlap(17, 1));
    let data = book.bind::<Endpoint>().expect("data account");
    let meta = book.bind::<Metadata>().expect("independent account");
    // SAFETY: System retires the same nonempty layout without allocating or unwinding.
    let heap = unsafe { FromAllocator::with_release(&System) };
    let options = SlabOptions {
        slot_size: 25,
        slot_align: 8,
        slab_size: 64,
    };
    let slab = Slab::try_indexed_in(heap, options, Inline::<1>::new()).expect("one page");
    let domain = Domain::new(Overlap::new(slab, data));
    let reader = domain.handle().tagged::<Reader>();
    let writer = domain.handle().tagged::<Writer>();
    assert!(prove_same_domain(&reader, &writer).is_some());
    let req = AllocRequest::try_new(Layout::from_size_align(17, 8).expect("layout")).expect("size");
    let goal = req.with_ceiling(24).expect("grant ceiling");
    let live = reader.try_allocate_zeroed(goal).expect("admitted");
    assert_eq!(live.request(), req);
    assert_eq!(live.granted_len(), 24);
    // SAFETY: All 24 bytes (not only the 17 requested) are initialized and exclusively owned.
    assert_eq!(unsafe { live.pointer().cast::<[u8; 24]>().read() }, [0; 24]);
    let held = book.snapshot();
    assert_eq!((held.overlap().held, held.blocks().held), (17, 1));

    // Only this synthetic metadata charge is quarantined; stopping the whole
    // book cannot confiscate the held data block or exempt it from retirement.
    let amount = BudgetCharge::metadata(1);
    let hold = meta.try_hold(amount).expect("metadata reserved");
    assert_eq!(
        hold.settle_parts(amount, amount),
        SettlementOutcome::QuarantinedBadSplit
    );
    assert_eq!(book.snapshot().metadata().uncertain, 1);
    assert_eq!(
        writer.try_allocate_zeroed(goal).expect_err("book corrupt"),
        AllocError::corrupt_state()
    );
    // SAFETY: Both handles dispatch to the same complete anchored endpoint.
    // We still own the sole current record and return its exact request unchanged.
    unsafe { writer.release(live) };
    assert_eq!(book.snapshot().overlap().charged, 0);
    assert_eq!(book.snapshot().blocks().charged, 0);
    // SAFETY: The one isolated unit was synthetic and no resource was activated.
    unsafe { meta.resolve(amount, false) };
    assert_eq!(book.snapshot().metadata().charged, 0);
    assert!(book.snapshot().corrupt());
}
