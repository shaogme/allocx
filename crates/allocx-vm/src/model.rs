//! In-process mapping simulator: real aligned provenance, no OS calls.

use core::{
    alloc::Layout,
    cell::UnsafeCell,
    mem::size_of_val,
    ptr::NonNull,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use crate::{
    PageState, VmError, VmMetadata, VmOperation, VmPlacement, VmPlacementError, VmPlacementKind,
    VmPlacementQueryError, VmSource,
    backend::{BatchResult, ReleaseResult, ReserveFailure, VmBackend},
};
use allocx_core::{AllocRequest, BudgetAxis, BudgetError, Inspect, InspectOutput, Lease, Vm};
use allocx_quota::{Book, BudgetLimits};
use allocx_source::{
    BoundedExtentSource, BudgetedExtents, ExtentSource, ReclaimFree, SourceError, SourceOutcome,
};

const PAGE: usize = 4096;
const LEN: usize = 8 * PAGE;
const REGION_ALIGN: usize = 2 * PAGE;
// A static with 8 KiB alignment exceeds the MSVC PE section alignment.
// Align a subrange instead, leaving one extra byte for the fault injector.
const STORAGE_LEN: usize = LEN + REGION_ALIGN;

struct Injection {
    calls: AtomicUsize,
    failure: AtomicUsize,
    prefix: AtomicUsize,
    uncertain: AtomicBool,
}

struct Simulated {
    bytes: UnsafeCell<[u8; STORAGE_LEN]>,
    claimed: AtomicBool,
    misaligned: AtomicBool,
    reserve: Injection,
    commit: Injection,
    discard: Injection,
    release: Injection,
}

const _: () = assert!(core::mem::align_of::<Simulated>() <= PAGE);

impl Injection {
    const fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            failure: AtomicUsize::new(usize::MAX),
            prefix: AtomicUsize::new(0),
            uncertain: AtomicBool::new(false),
        }
    }

    fn count(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }

    fn fail_after(&self, successful: usize, uncertain: bool) {
        self.failure
            .store(self.count() + successful, Ordering::Relaxed);
        self.uncertain.store(uncertain, Ordering::Relaxed);
    }

    fn fail_with_prefix(&self, prefix: usize) {
        self.fail_after(0, true);
        self.prefix.store(prefix, Ordering::Relaxed);
    }

    fn run(&self) -> BatchResult {
        let index = self.calls.fetch_add(1, Ordering::Relaxed);
        if index == self.failure.load(Ordering::Relaxed) {
            return BatchResult::Failed {
                confirmed: self.prefix.swap(0, Ordering::Relaxed),
                uncertain: usize::from(self.uncertain.load(Ordering::Relaxed)),
            };
        }
        BatchResult::Complete
    }
}

impl Simulated {
    const fn new() -> Self {
        Self {
            bytes: UnsafeCell::new([0; STORAGE_LEN]),
            claimed: AtomicBool::new(false),
            misaligned: AtomicBool::new(false),
            reserve: Injection::new(),
            commit: Injection::new(),
            discard: Injection::new(),
            release: Injection::new(),
        }
    }
}

// SAFETY: Only one mapping owner can claim the region at a time. Neither the
// backend nor the test harness accesses the bytes while a mapping is live.
unsafe impl Sync for Simulated {}

// SAFETY: Storage has static lifetime, page alignment and the capacity checked
// below. The source passes a whole, unleased mapping on every release.
unsafe impl VmBackend for Simulated {
    fn page_size(&self) -> Option<usize> {
        Some(PAGE)
    }

    fn reserve(&self, length: usize) -> Result<NonNull<u8>, ReserveFailure> {
        if let BatchResult::Failed { uncertain, .. } = self.reserve.run() {
            return if uncertain != 0 {
                Err(ReserveFailure::OwnershipLost)
            } else {
                Err(ReserveFailure::Denied)
            };
        }
        if length > LEN || self.claimed.swap(true, Ordering::AcqRel) {
            return Err(ReserveFailure::Denied);
        }
        let storage = self.bytes.get().cast::<u8>();
        let phase = storage.align_offset(REGION_ALIGN);
        debug_assert!(phase < REGION_ALIGN);
        let offset = phase + usize::from(self.misaligned.load(Ordering::Relaxed));
        // SAFETY: Offset is at most REGION_ALIGN, leaving LEN bytes in storage.
        let base = unsafe { storage.add(offset) };
        Ok(NonNull::new(base).expect("static mapping"))
    }

    unsafe fn commit(&self, _: NonNull<u8>, _: usize, _: usize) -> BatchResult {
        self.commit.run()
    }

    unsafe fn decommit(&self, _: NonNull<u8>, _: usize, _: usize) -> BatchResult {
        self.discard.run()
    }

    unsafe fn release(&self, _: NonNull<u8>, _: usize) -> ReleaseResult {
        if let BatchResult::Failed { uncertain, .. } = self.release.run() {
            return ReleaseResult::Failed {
                still_owned: uncertain == 0,
            };
        }
        self.claimed.store(false, Ordering::Release);
        ReleaseResult::Released
    }

    fn supports_placement(&self, _: VmPlacementKind) -> bool {
        true
    }

    fn configure_placement(
        &self,
        _: NonNull<u8>,
        _: usize,
        _: VmPlacement<'_>,
    ) -> Result<(), VmPlacementError> {
        Err(VmPlacementError::Backend)
    }

    fn query_placement(&self, _: NonNull<u8>, _: usize) -> Result<usize, VmPlacementQueryError> {
        Err(VmPlacementQueryError::Unsupported)
    }
}

fn request(size: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(size, 1).expect("layout")).expect("request")
}

fn limits() -> BudgetLimits {
    BudgetLimits::unlimited()
        .with_reservation(LEN)
        .with_committed(3 * PAGE)
}

#[test]
fn preflight_charges_full_borrowed_table_and_rounded_reservation_before_mapping() {
    static OS: Simulated = Simulated::new();
    let mut states = [PageState::Leased; 11];
    let table = size_of_val(&states);
    for (limit, axis) in [
        (limits().with_metadata(table - 1), BudgetAxis::Metadata),
        (limits().with_reservation(LEN - 1), BudgetAxis::Reservation),
    ] {
        let book = Book::<1>::new(limit);
        let error = VmSource::try_new_with_backend(
            LEN - 1,
            &mut states,
            &OS,
            book.bind::<Vm>().expect("port"),
        )
        .err()
        .expect("must reject");
        assert!(
            matches!(error.error(), VmError::Budget(BudgetError::Limit { axis: denied, .. }) if denied == axis)
        );
        let (unchanged, port) = error.into_parts();
        assert!(matches!(unchanged, VmMetadata::Flat(slice) if slice == [PageState::Leased; 11]));
        drop(port);
        assert_eq!(book.snapshot().metadata.charged, 0);
        assert_eq!(book.snapshot().reservation.charged, 0);
    }
    let book = Book::<1>::new(limits().with_metadata(table));
    for invalid in [0, usize::MAX, isize::MAX as usize] {
        let error = VmSource::try_new_with_backend(
            invalid,
            &mut states,
            &OS,
            book.bind::<Vm>().expect("port"),
        )
        .err()
        .expect("invalid size");
        assert_eq!(error.error(), VmError::InvalidReservationSize);
    }
    assert_eq!(OS.reserve.count(), 0);
    OS.reserve.fail_after(0, false);
    let failure =
        VmSource::try_new_with_backend(LEN, &mut states, &OS, book.bind::<Vm>().expect("port"))
            .err()
            .expect("injected reserve failure");
    assert_eq!(failure.error(), VmError::Backend(VmOperation::Reserve));
    let (VmMetadata::Flat(states), port) = failure.into_parts() else {
        panic!("flat table")
    };
    assert_eq!(book.snapshot().metadata.held, 0);
    assert_eq!(book.snapshot().reservation.charged, 0);
    let source = VmSource::try_new_with_backend(LEN - 1, states, &OS, port).expect("exact caps");
    assert_eq!(source.page_states().len(), 8);
    assert_eq!(book.snapshot().metadata.held, table);
    assert_eq!(book.snapshot().reservation.held, LEN);
    drop(source);
    assert_eq!(states[8..], [PageState::Leased; 3]);
    book.stop_admission();
    assert!(book.is_drained());
}

#[test]
fn failed_construction_cleanup_keeps_only_unreturned_mapping_debt() {
    static CLEAN: Simulated = Simulated::new();
    static HELD: Simulated = Simulated::new();
    static UNKNOWN: Simulated = Simulated::new();
    static LOST: Simulated = Simulated::new();
    HELD.release.fail_after(0, false);
    UNKNOWN.release.fail_after(0, true);
    LOST.reserve.fail_after(0, true);
    for (os, expected) in [
        (&CLEAN, (0, 0)),
        (&HELD, (LEN, 0)),
        (&UNKNOWN, (0, LEN)),
        (&LOST, (0, LEN)),
    ] {
        os.misaligned.store(true, Ordering::Relaxed);
        let book = Book::<1>::new(limits());
        let mut states = [PageState::Leased; 8];
        let failure =
            VmSource::try_new_with_backend(LEN, &mut states, os, book.bind::<Vm>().expect("port"))
                .err()
                .expect("misaligned mapping");
        assert!(failure.cleanup_bytes() == if expected == (0, 0) { 0 } else { LEN });
        // Before dropping the failed owner, record any conservative mapping debit.
        let snapshot = book.snapshot();
        assert!(!snapshot.corrupt);
        assert_eq!(snapshot.metadata.charged, 0);
        assert_eq!(
            (snapshot.reservation.held, snapshot.reservation.uncertain),
            expected
        );
        assert!(
            matches!(failure.into_metadata(), VmMetadata::Flat(slice) if slice == [PageState::Leased; 8])
        );
        // Known retained addresses get one final close attempt, not a presumed refund.
        if expected.0 != 0 {
            assert_eq!(book.snapshot().reservation.charged, 0);
        }
        if expected.1 != 0 {
            assert_eq!(
                book.bind::<Vm>().err(),
                Some(BudgetError::MetadataExhausted)
            );
        }
    }
}

#[test]
fn partial_activation_and_discard_charge_only_confirmed_progress() {
    static OS: Simulated = Simulated::new();
    let book = Book::<2>::new(limits().with_retained(3 * PAGE));
    let mut states = [PageState::ReservedFree; 8];
    let source =
        VmSource::try_new_with_backend(LEN, &mut states, &OS, book.bind::<Vm>().expect("vm"))
            .expect("reserve");
    let over_aligned =
        AllocRequest::try_new(Layout::from_size_align(2 * PAGE + 1, 2 * PAGE).expect("layout"))
            .expect("request");
    assert_eq!(source.max_extent_len(over_aligned), Ok(3 * PAGE));
    let mut roots = BudgetedExtents::new(source, book.bind::<Lease>().expect("roots"));
    assert_eq!(
        roots.try_acquire(request(3 * PAGE + 1)).err(),
        Some(SourceError::QuotaExceeded)
    );
    assert_eq!(OS.commit.count(), 0);
    OS.commit.fail_after(1, false);
    assert!(matches!(
        roots.try_acquire(over_aligned),
        Err(SourceError::Backend { code: 2, .. })
    ));
    let progress = book.snapshot();
    assert_eq!(progress.reservation.held, LEN);
    assert_eq!(progress.committed.peak_charged, 3 * PAGE);
    assert_eq!(progress.committed.held, PAGE);
    assert_eq!(progress.committed.uncertain, 0);
    assert_eq!(progress.retained.charged, 0);
    let extent = roots.try_acquire(over_aligned).expect("retry");
    assert_eq!(extent.base().as_ptr().addr() % (2 * PAGE), 0);
    assert_eq!(OS.commit.count(), 4);
    assert_eq!(book.snapshot().committed.held, 3 * PAGE);
    assert_eq!(book.snapshot().retained.held, 3 * PAGE);
    assert_eq!(
        roots
            .try_reclaim_free(usize::MAX)
            .expect("protected")
            .bytes_decommitted(),
        0
    );
    // SAFETY: This entire lease is live and has no derived owners.
    unsafe { roots.release_extent(extent) };
    assert_eq!(book.snapshot().retained.held, 0);
    assert_eq!(book.snapshot().committed.held, 3 * PAGE);
    OS.discard.fail_after(1, false);
    let failure = roots
        .try_reclaim_free(usize::MAX)
        .expect_err("partial discard");
    assert_eq!(failure.completed().bytes_decommitted(), PAGE);
    assert_eq!(
        failure.completed().committed_bytes_remaining(),
        Some(2 * PAGE)
    );
    assert_eq!(failure.quarantined_bytes(), 0);
    assert_eq!(book.snapshot().committed.held, 2 * PAGE);
    let SourceOutcome::Released((mut source, _)) = roots.try_into_parts() else {
        panic!("no lease should remain")
    };
    source.try_close().expect("close");
    drop(source);
    book.stop_admission();
    assert!(book.is_drained());
}

#[test]
fn uncertain_pages_require_positive_reactivation_or_whole_mapping_release() {
    static OS: Simulated = Simulated::new();
    let book = Book::<1>::new(limits());
    let mut states = [PageState::ReservedFree; 8];
    let mut source =
        VmSource::try_new_with_backend(LEN, &mut states, &OS, book.bind::<Vm>().expect("port"))
            .expect("reserve");
    OS.commit.fail_after(1, true);
    let error = source
        .try_acquire_detailed(request(3 * PAGE))
        .err()
        .expect("uncertain second commit");
    assert_eq!(error.confirmed_bytes(), PAGE);
    assert_eq!(error.quarantined_bytes(), PAGE);
    assert_eq!(
        source.page_states().get(1).expect("page"),
        PageState::Quarantined
    );
    assert_eq!(
        source.page_states().get(2).expect("page"),
        PageState::ReservedFree
    );
    assert_eq!(source.leased_pages(), 0);
    assert_eq!(source.committed_bytes(), None);
    assert_eq!(book.snapshot().committed.held, PAGE);
    assert_eq!(book.snapshot().committed.uncertain, PAGE);
    let mut nodes = [None; 1];
    let mut counters = [None; 9];
    let mut inspect = InspectOutput::new(&mut nodes, &mut counters).expect("inspect");
    source.inspect(&mut inspect, None);
    assert_eq!(
        inspect.nodes()[0]
            .expect("node")
            .stats()
            .source_committed_bytes(),
        None
    );
    assert_eq!(
        inspect
            .counters()
            .iter()
            .flatten()
            .find(|c| c.name() == "allocx-vm::commit_upper")
            .map(|c| c.value()),
        Some(2 * PAGE)
    );
    #[cfg(feature = "inspect-ext")]
    for budget in [7, 8] {
        use crate::diag::{BOUNDS, COMMITS, LONGEST};
        use allocx_core::diagnostics::{DiagnosticRequest, Reading::*, Reason};
        let defs = [LONGEST, BOUNDS, COMMITS];
        let mut nodes = [None];
        let mut records = [None; 3];
        let mut out = InspectOutput::with_diagnostics(
            &mut nodes,
            &mut [],
            &mut records,
            DiagnosticRequest::selected(&defs).with_scan_budget(budget),
        )
        .expect("output");
        out.capture(&source);
        assert_eq!(OS.commit.count(), 2);
        let get = |def| {
            out.diagnostics()
                .iter()
                .flatten()
                .find(|r| r.def == def)
                .expect("reading")
                .value
        };
        assert_eq!(
            get(&BOUNDS),
            Bounds {
                low: PAGE,
                high: 2 * PAGE
            }
        );
        assert_eq!(
            get(&LONGEST),
            if budget == 7 {
                Unavailable(Reason::ScanDenied)
            } else {
                Exact(6)
            }
        );
        assert_eq!(
            out.diagnostic_report().expect("enabled").scan_used,
            if budget == 7 { 0 } else { 8 }
        );
        #[cfg(feature = "diagnostics")]
        assert_eq!(get(&COMMITS), Exact(2));
    }
    // Page 1 separates the confirmed prefix from all other free pages.
    let refusal = source
        .try_acquire_detailed(request(2 * PAGE))
        .err()
        .expect("need two fresh pages");
    assert_eq!(refusal.error(), SourceError::QuotaExceeded);
    assert!(matches!(refusal.budget(), Some(BudgetError::Limit {
        axis: BudgetAxis::Committed, available: PAGE, requested, ..
    }) if requested == 2 * PAGE));
    assert_eq!(OS.commit.count(), 2);
    let extent = source
        .try_acquire(request(PAGE))
        .expect("reuse confirmed page");
    assert_eq!(OS.commit.count(), 2);
    assert_eq!(
        source
            .try_decommit_free(usize::MAX)
            .expect("lease + quarantine")
            .bytes_decommitted(),
        0
    );
    assert_eq!(OS.discard.count(), 0);
    OS.commit.fail_after(0, false);
    assert!(source.try_reactivate_quarantined(1).is_err());
    assert_eq!(book.snapshot().committed.uncertain, PAGE);
    assert_eq!(source.try_reactivate_quarantined(1), Ok(PAGE));
    assert_eq!(source.committed_bytes(), Some(2 * PAGE));
    assert_eq!(book.snapshot().committed.held, 2 * PAGE);
    assert_eq!(book.snapshot().committed.uncertain, 0);
    // SAFETY: The first page remains leased and unaliased.
    unsafe { source.release_extent(extent) };
    OS.discard.fail_after(1, true);
    let partial = source
        .try_decommit_free(2 * PAGE)
        .expect_err("ambiguous discard");
    assert_eq!(partial.completed().bytes_decommitted(), PAGE);
    assert_eq!(partial.completed().committed_bytes_remaining(), None);
    assert_eq!(partial.quarantined_bytes(), PAGE);
    assert_eq!(book.snapshot().committed.held, 0);
    assert_eq!(book.snapshot().committed.uncertain, PAGE);
    source.try_close().expect("confirmed unmap");
    drop(source);
    book.stop_admission();
    assert!(book.is_drained());
}

#[test]
fn placement_reset_requires_a_new_v_ticket_and_never_reuses_a_stale_address() {
    static OS: Simulated = Simulated::new();
    let book = Book::<1>::new(limits());
    let mut states = [PageState::ReservedFree; 8];
    let mut source =
        VmSource::try_new_with_backend(LEN, &mut states, &OS, book.bind::<Vm>().expect("port"))
            .expect("reserve");
    assert_eq!(
        source.try_configure_placement(VmPlacement::Preferred(0)),
        Err(VmPlacementError::Backend)
    );
    assert!(source.try_acquire(request(1)).is_err());
    OS.release.fail_after(0, false);
    assert_eq!(
        source.try_reset_placement(),
        Err(VmPlacementError::Reset(VmOperation::Release))
    );
    assert_eq!(book.snapshot().reservation.held, LEN);
    assert_eq!(OS.reserve.count(), 1);
    assert_eq!(source.confirmed_reserved_bytes(), Some(LEN));
    book.stop_admission();
    assert_eq!(
        source.try_reset_placement(),
        Err(VmPlacementError::Budget(BudgetError::Closed))
    );
    assert_eq!(source.confirmed_reserved_bytes(), Some(0));
    assert_eq!(book.snapshot().reservation.charged, 0);
    assert_eq!(book.snapshot().metadata.held, 8);
    assert!(source.try_acquire(request(1)).is_err());
    assert_eq!(OS.reserve.count(), 1);
    source.try_close().expect("already unmapped");
    drop(source);
    assert_eq!(OS.release.count(), 2);
    assert!(book.is_drained());
}

#[test]
fn placement_replacement_preserves_only_the_bound_table_across_mappings() {
    static SUCCESS: Simulated = Simulated::new();
    static FAILURE: Simulated = Simulated::new();
    FAILURE.reserve.fail_after(1, false);
    for (os, success) in [(&SUCCESS, true), (&FAILURE, false)] {
        let book = Book::<1>::new(limits().with_metadata(8));
        let mut states = [PageState::ReservedFree; 8];
        let mut source =
            VmSource::try_new_with_backend(LEN, &mut states, os, book.bind::<Vm>().expect("port"))
                .expect("reserve");
        assert!(
            source
                .try_configure_placement(VmPlacement::Preferred(0))
                .is_err()
        );
        let reset = source.try_reset_placement();
        if success {
            assert_eq!(reset, Ok(()));
        } else {
            let error = reset.expect_err("replacement failure");
            assert_eq!(error, VmPlacementError::Reset(VmOperation::Reserve));
            assert!(matches!(
                error.source_error(),
                SourceError::Backend { code: 1, .. }
            ));
        }
        assert_eq!(os.reserve.count(), 2);
        assert_eq!(os.release.count(), 1);
        assert_eq!(book.snapshot().metadata.held, 8);
        assert_eq!(
            book.snapshot().reservation.held,
            if success { LEN } else { 0 }
        );
        if success {
            let extent = source.try_acquire(request(1)).expect("new mapping");
            // SAFETY: No live use of this lease remains.
            unsafe { source.release_extent(extent) };
        } else {
            assert!(source.try_acquire(request(1)).is_err());
        }
        source.try_close().expect("confirmed close");
        drop(source);
        book.stop_admission();
        assert!(book.is_drained());
    }
}

#[test]
fn uncertain_close_detaches_address_once_and_cannot_double_quarantine() {
    static OS: Simulated = Simulated::new();
    let book = Book::<1>::new(limits());
    let mut states = [PageState::ReservedFree; 8];
    let mut source =
        VmSource::try_new_with_backend(LEN, &mut states, &OS, book.bind::<Vm>().expect("port"))
            .expect("reserve");
    OS.commit.fail_after(1, true);
    assert!(source.try_acquire(request(2 * PAGE)).is_err());
    OS.release.fail_after(0, true);
    assert_eq!(source.try_close(), Err(VmError::OwnershipLost));
    assert_eq!(source.confirmed_reserved_bytes(), None);
    assert_eq!(source.commit_bounds().quarantined_bytes(), 2 * PAGE);
    assert_eq!(book.snapshot().reservation.uncertain, LEN);
    assert_eq!(book.snapshot().committed.uncertain, 2 * PAGE);
    assert_eq!(book.snapshot().committed.held, 0);
    assert!(source.try_acquire(request(1)).is_err());
    assert!(source.try_reactivate_quarantined(1).is_err());
    let stopped = source
        .try_decommit_free(1)
        .expect_err("unavailable mapping");
    assert_eq!(stopped.completed().bytes_decommitted(), 0);
    assert!(source.try_close().is_err());
    assert_eq!(OS.release.count(), 1);
    drop(source);
    assert_eq!(book.snapshot().metadata.charged, 0);
    assert_eq!(book.snapshot().reservation.charged, LEN);
    assert_eq!(book.snapshot().committed.charged, 2 * PAGE);
    assert!(!book.snapshot().corrupt);
}

#[test]
fn live_drop_unbinds_table_without_cancelling_v_or_c() {
    static OS: Simulated = Simulated::new();
    let book = Book::<1>::new(limits());
    let mut states = [PageState::ReservedFree; 8];
    let mut source =
        VmSource::try_new_with_backend(LEN, &mut states, &OS, book.bind::<Vm>().expect("port"))
            .expect("reserve");
    let extent = source.try_acquire(request(1)).expect("lease");
    let error = source.try_close().expect_err("live block");
    assert_eq!(error, VmError::ActiveLeases(1));
    drop(source);
    assert_eq!(OS.release.count(), 0);
    assert_eq!(book.snapshot().reservation.held, LEN);
    assert_eq!(book.snapshot().committed.held, PAGE);
    assert_eq!(book.snapshot().metadata.held, 0);
    assert_eq!(states[0], PageState::Leased);
    assert_eq!(extent.len(), PAGE);
    assert_eq!(
        book.bind::<Vm>().err(),
        Some(BudgetError::MetadataExhausted)
    );
}

#[test]
fn failed_replacement_cleanup_cannot_claim_the_reservation_was_freed() {
    static OS: Simulated = Simulated::new();
    let book = Book::<1>::new(limits());
    let mut states = [PageState::ReservedFree; 8];
    let mut source =
        VmSource::try_new_with_backend(LEN, &mut states, &OS, book.bind::<Vm>().expect("port"))
            .expect("reserve");
    assert!(
        source
            .try_configure_placement(VmPlacement::Preferred(0))
            .is_err()
    );
    OS.misaligned.store(true, Ordering::Relaxed);
    OS.release.fail_after(1, true);
    assert_eq!(
        source.try_reset_placement(),
        Err(VmPlacementError::Reset(VmOperation::Release))
    );
    assert_eq!(source.confirmed_reserved_bytes(), None);
    assert_eq!(source.reserved_bytes(), LEN);
    assert_eq!(book.snapshot().reservation.uncertain, LEN);
    assert!(source.try_acquire(request(1)).is_err());
    assert!(source.try_close().is_err());
    assert_eq!(OS.release.count(), 2);
    drop(source);
    assert_eq!(book.snapshot().metadata.held, 0);
    assert!(!book.snapshot().corrupt);
}

#[test]
fn alignment_gap_stays_unleased_and_unactivated() {
    static OS: Simulated = Simulated::new();
    let book = Book::<1>::new(limits());
    let mut states = [PageState::ReservedFree; 8];
    let mut source =
        VmSource::try_new_with_backend(LEN, &mut states, &OS, book.bind::<Vm>().expect("port"))
            .expect("reserve");
    let first = source.try_acquire(request(1)).expect("prefix");
    let aligned =
        AllocRequest::try_new(Layout::from_size_align(PAGE + 1, 2 * PAGE).expect("layout"))
            .expect("request");
    let second = source.try_acquire(aligned).expect("aligned suffix");
    assert_eq!(
        second.base().as_ptr().addr() - first.base().as_ptr().addr(),
        2 * PAGE
    );
    assert_eq!(
        source.page_states().get(1).expect("page"),
        PageState::ReservedFree
    );
    assert_eq!(source.leased_pages(), 3);
    assert_eq!(book.snapshot().committed.charged, 3 * PAGE);
    // SAFETY: The two entire leases are disjoint and unused.
    unsafe {
        source.release_extent(first);
        source.release_extent(second);
    }
    source.try_close().expect("close");
    drop(source);
    book.stop_admission();
    assert!(book.is_drained());
}

#[test]
fn every_failed_page_preserves_its_confirmed_prefix_and_unvisited_suffix() {
    static OS: Simulated = Simulated::new();
    for position in 0..8 {
        for uncertain in [false, true] {
            for activation in [true, false] {
                let book = Book::<1>::new(limits().with_committed(LEN));
                let mut states = [PageState::ReservedFree; 8];
                let mut source = VmSource::try_new_with_backend(
                    LEN,
                    &mut states,
                    &OS,
                    book.bind::<Vm>().expect("port"),
                )
                .expect("reserve");
                let isolated = usize::from(uncertain);
                let expected = if activation {
                    OS.commit.fail_after(position, uncertain);
                    let error = source
                        .try_acquire_detailed(request(LEN))
                        .err()
                        .expect("fault");
                    assert_eq!(error.confirmed_bytes(), position * PAGE);
                    assert_eq!(error.quarantined_bytes(), isolated * PAGE);
                    position
                } else {
                    let lease = source.try_acquire(request(LEN)).expect("fill");
                    // SAFETY: Entire lease is still live and unused.
                    unsafe { source.release_extent(lease) };
                    OS.discard.fail_after(position, uncertain);
                    let error = source.try_decommit_free(LEN).expect_err("fault");
                    assert_eq!(error.completed().bytes_decommitted(), position * PAGE);
                    assert_eq!(error.quarantined_bytes(), isolated * PAGE);
                    8 - position - isolated
                };
                for (index, state) in source.page_states().iter().enumerate() {
                    let expected_state = if index == position && uncertain {
                        PageState::Quarantined
                    } else if (index < position) == activation {
                        PageState::CommittedFree
                    } else {
                        PageState::ReservedFree
                    };
                    assert_eq!(state, expected_state);
                }
                let c = book.snapshot().committed;
                assert_eq!(c.held, expected * PAGE);
                assert_eq!(c.uncertain, isolated * PAGE);
                assert_eq!(c.pending, 0);
                assert_eq!(c.charged, source.commit_bounds().committed_upper_bytes());
                source.try_close().expect("confirmed cleanup");
                drop(source);
                book.stop_admission();
                assert!(book.is_drained());
            }
        }
    }
}

#[test]
fn indexed_batches_share_exact_budget_and_isolate_only_unconfirmed_pages() {
    use crate::{PurgeLimits, VmMode, VmOptions, VmPlan};
    use core::mem::MaybeUninit;
    static OS: Simulated = Simulated::new();
    #[repr(align(8))]
    struct Index([MaybeUninit<u8>; 1024]);
    let mut storage = Index([MaybeUninit::uninit(); 1024]);
    let plan = VmPlan::plan(
        &OS,
        LEN,
        VmMode::Runs,
        VmOptions {
            max_batch_pages: 4,
            ..VmOptions::default()
        },
        &[2 * PAGE],
    )
    .expect("plan");
    let limits = limits()
        .with_committed(4 * PAGE)
        .with_metadata(storage.0.len());
    let book = Book::<1>::new(limits);
    let port = book.bind::<Vm>().expect("port");
    let mut source =
        VmSource::open_budgeted(Ok(plan), VmMetadata::Indexed(&mut storage.0), &OS, port)
            .expect("source");
    assert_eq!(book.snapshot().metadata.held, 1024);
    OS.commit.fail_with_prefix(1);
    let error = source
        .try_acquire_detailed(request(4 * PAGE))
        .err()
        .expect("partial batch");
    assert_eq!(
        (error.confirmed_bytes(), error.quarantined_bytes()),
        (PAGE, PAGE)
    );
    assert_eq!(
        (
            book.snapshot().committed.held,
            book.snapshot().committed.uncertain
        ),
        (PAGE, PAGE)
    );
    assert_eq!(source.leased_pages(), 0);
    assert_eq!(source.page_states().get(2), Some(PageState::ReservedFree));
    let before = OS.commit.count();
    #[cfg(feature = "inspect-ext")]
    {
        use crate::diag::LONGEST;
        use allocx_core::diagnostics::{DiagnosticRequest, Reading::Exact};
        let mut nodes = [None];
        let mut rows = [None; 2];
        let defs = [LONGEST];
        let alignments = [2 * PAGE, PAGE];
        let mut out = InspectOutput::with_diagnostics(
            &mut nodes,
            &mut [],
            &mut rows,
            DiagnosticRequest::selected(&defs).with_alignments(&alignments),
        )
        .expect("out");
        out.capture(&source);
        assert_eq!(out.diagnostic_report().expect("summary").scan_used, 0);
        let result = out.diagnostics();
        assert_eq!(result.len(), 2);
        let page = result[0].expect("page");
        assert_eq!(page.index, Some(PAGE));
        assert_eq!(page.value, Exact(6));
        let higher = result[1].expect("2 pages");
        assert_eq!(higher.index, Some(2 * PAGE));
        assert!(matches!(higher.value, Exact(5 | 6)));
        assert_eq!(OS.commit.count(), before);
    }
    let error = source
        .try_acquire_detailed(request(5 * PAGE))
        .err()
        .expect("budget denial");
    assert_eq!(error.error(), SourceError::QuotaExceeded);
    assert_eq!(OS.commit.count(), before);
    let report = source
        .try_repair(
            1..2,
            PurgeLimits {
                max_pages: 1,
                max_calls: 1,
                max_checks: 1,
            },
        )
        .expect("repair");
    assert_eq!(report.completed_pages, 1);
    assert_eq!(book.snapshot().committed.charged, 2 * PAGE);
    let lease = source
        .try_acquire(request(4 * PAGE))
        .expect("no duplicate charge");
    // SAFETY: A single complete lease, no derived pointers.
    unsafe { source.release_extent(lease) };
    OS.discard.fail_with_prefix(1);
    let error = source
        .try_decommit_free(4 * PAGE)
        .expect_err("partial discard");
    assert_eq!(
        (
            error.completed().bytes_decommitted(),
            error.quarantined_bytes()
        ),
        (PAGE, PAGE)
    );
    assert_eq!(
        (
            book.snapshot().committed.held,
            book.snapshot().committed.uncertain
        ),
        (2 * PAGE, PAGE)
    );
    assert_eq!(source.page_states().get(1), Some(PageState::Quarantined));
    assert!(matches!(
        source.try_into_metadata(),
        crate::VmFinish::Closed(VmMetadata::Indexed(_))
    ));
    book.stop_admission();
    assert!(book.is_drained());
}
