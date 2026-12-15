//! No FFI here: every mock reservation is a real, aligned test allocation.
//! The script models uncertainty, not physical permission changes.
extern crate std;

use core::{
    alloc::Layout,
    mem::MaybeUninit,
    ops::Range,
    ptr::NonNull,
    sync::atomic::{
        AtomicBool, AtomicUsize,
        Ordering::{Acquire, Relaxed, Release},
    },
};
use std::{
    alloc::{alloc, dealloc},
    sync::Mutex,
    vec,
    vec::Vec,
};

use allocx_core::{AllocRequest, Inspect, InspectOutput};
use allocx_source::{Extent, ExtentSource, SourceError};

use crate::{
    BatchFailure, CommitBounds, MappingState, PageLayoutError, PageState,
    PageState::{CommittedFree as C, Leased as L, Quarantined as Q, ReservedFree as R},
    PurgeLimits, PurgePolicy, StepStop, VmError, VmFinish, VmMetadata, VmMode, VmOperation,
    VmOptions, VmPlacement, VmPlacementError, VmPlacementKind, VmPlacementQueryError, VmPlan,
    VmSource,
    backend::{BatchResult, ReleaseResult, ReserveFailure, VmBackend},
};

const P: usize = 4096;
const ALL: PurgeLimits = PurgeLimits {
    max_pages: usize::MAX,
    max_calls: usize::MAX,
    max_checks: usize::MAX,
};
const MODES: [VmMode; 3] = [VmMode::Flat, VmMode::Bitmap, VmMode::Runs];

#[repr(align(8))]
struct Storage([MaybeUninit<u8>; 8192]);

#[derive(Default)]
struct Script {
    calls: Vec<(bool, Range<usize>)>,
    fail: Option<(usize, BatchResult)>,
}

struct Mock {
    size: usize,
    script: Mutex<Script>,
    reserves: AtomicUsize,
    releases: AtomicUsize,
    address: AtomicUsize,
    offset: AtomicUsize,
    misalign: AtomicBool,
    lose: AtomicBool,
    retain: AtomicBool,
    deny: AtomicBool,
}

impl Mock {
    fn new(size: usize) -> Self {
        Self {
            size,
            script: Mutex::default(),
            reserves: AtomicUsize::default(),
            releases: AtomicUsize::default(),
            address: AtomicUsize::default(),
            offset: AtomicUsize::default(),
            misalign: AtomicBool::default(),
            lose: AtomicBool::default(),
            retain: AtomicBool::default(),
            deny: AtomicBool::default(),
        }
    }

    fn geometry(&self, len: usize) -> Layout {
        Layout::from_size_align(len + 8 * self.size, 8 * self.size).expect("geometry")
    }

    fn transition(
        &self,
        ptr: NonNull<u8>,
        length: usize,
        pages: usize,
        commit: bool,
    ) -> BatchResult {
        let offset = ptr.addr().get() - self.address.load(Relaxed);
        assert_eq!(offset % self.size, 0);
        assert!(pages != 0);
        assert_eq!(length, self.size * pages);
        let first = offset / self.size;
        let mut s = self.script.lock().expect("script");
        let i = s.calls.len();
        s.calls.push((commit, first..first + pages));
        if let Some((n, result)) = s.fail
            && i == n
        {
            return result;
        }
        BatchResult::Complete
    }

    fn calls(&self) -> Vec<(bool, Range<usize>)> {
        self.script.lock().expect("script").calls.clone()
    }

    fn fail(&self, call: usize, confirmed: usize, uncertain: usize) {
        let mut s = self.script.lock().expect("script");
        s.fail = Some((
            s.calls.len() + call,
            BatchResult::Failed {
                confirmed,
                uncertain,
            },
        ));
    }
}

// SAFETY: A single test owner has a fresh allocation with exactly matching
// deallocation. Scripted uncertainty never makes an invalid pointer available.
unsafe impl VmBackend for Mock {
    fn page_size(&self) -> Option<usize> {
        Some(self.size)
    }

    fn reserve(&self, len: usize) -> Result<NonNull<u8>, ReserveFailure> {
        let n = self.reserves.fetch_add(1, Relaxed);
        if self.deny.swap(false, Relaxed) {
            return Err(ReserveFailure::Denied);
        }
        if self
            .address
            .compare_exchange(0, usize::MAX, Acquire, Relaxed)
            .is_err()
        {
            return Err(ReserveFailure::Denied);
        }
        let offset =
            n.wrapping_add(1) % 8 * self.size + usize::from(self.misalign.swap(false, Relaxed));
        // SAFETY: The planned nonempty range has at least this much phase padding.
        let Some(raw) = NonNull::new(unsafe { alloc(self.geometry(len)) }) else {
            self.address.store(0, Release);
            return Err(ReserveFailure::Denied);
        };
        self.offset.store(offset, Relaxed);
        // SAFETY: Offset is strictly smaller than the allocated prefix allowance.
        let ptr = unsafe { raw.add(offset) };
        self.address.store(ptr.addr().get(), Release);
        Ok(ptr)
    }

    unsafe fn commit(&self, ptr: NonNull<u8>, length: usize, pages: usize) -> BatchResult {
        self.transition(ptr, length, pages, true)
    }

    unsafe fn decommit(&self, ptr: NonNull<u8>, length: usize, pages: usize) -> BatchResult {
        self.transition(ptr, length, pages, false)
    }

    unsafe fn release(&self, ptr: NonNull<u8>, length: usize) -> ReleaseResult {
        self.releases.fetch_add(1, Relaxed);
        if self.retain.swap(false, Relaxed) {
            return ReleaseResult::Failed { still_owned: true };
        }
        assert_eq!(self.address.load(Acquire), ptr.addr().get());
        // SAFETY: Same origin, offset and layout as the matching reserve.
        unsafe {
            dealloc(
                ptr.as_ptr().sub(self.offset.load(Relaxed)),
                self.geometry(length),
            )
        };
        self.address.store(0, Release);
        if self.lose.swap(false, Relaxed) {
            ReleaseResult::Failed { still_owned: false }
        } else {
            ReleaseResult::Released
        }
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
        Err(VmPlacementQueryError::Unavailable)
    }
}

fn request(size: usize, align: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(size, align).expect("layout")).expect("request")
}

fn fixture(
    f: &Mock,
    mode: VmMode,
    n: usize,
    options: VmOptions,
    run: impl FnOnce(&mut VmSource<'_>),
) {
    let mut flat = vec![L; n + 2];
    let mut buf = Storage([MaybeUninit::new(13); 8192]);
    let columns = [f.size * 4, f.size * 8];
    let plan = VmPlan::plan(
        f,
        f.size * n,
        mode,
        options,
        if mode == VmMode::Runs { &columns } else { &[] },
    )
    .expect("plan");
    let metadata = if mode == VmMode::Flat {
        VmMetadata::Flat(&mut flat)
    } else {
        VmMetadata::Indexed(&mut buf.0)
    };
    let mut source = VmSource::open(Ok(plan), metadata, f).expect("reservation");
    run(&mut source);
    match source.try_into_metadata() {
        VmFinish::Closed(VmMetadata::Flat(table)) => assert_eq!(&table[n..], &[L, L]),
        VmFinish::Closed(VmMetadata::Indexed(buffer)) => {
            assert_eq!(buffer.len(), 8192);
            // SAFETY: Initialized before binding and outside the exact metadata prefix.
            assert_eq!(
                unsafe { buffer[plan.metadata_layout().size()].assume_init() },
                13
            );
        }
        _ => panic!("fixture still owns leases"),
    }
}

fn release(source: &mut VmSource<'_>, extent: Extent) {
    // SAFETY: The test oracle passes each unchanged lease back exactly once.
    unsafe { source.release_extent(extent) }
}

fn check(source: &VmSource<'_>, states: &[PageState]) {
    assert!(source.page_states().iter().eq(states.iter().copied()));
    let count = |state| states.iter().filter(|&&item| item == state).count();
    assert_eq!(source.leased_pages(), count(L));
    assert_eq!(source.committed_free_pages(), count(C));
    assert_eq!(source.quarantined_pages(), count(Q));
    let lower = (count(L) + count(C)) * source.page_size();
    let upper = lower + count(Q) * source.page_size();
    assert_eq!(source.commit_bounds(), CommitBounds { lower, upper });
    assert_eq!(source.committed_bytes(), (lower == upper).then_some(lower));
}

#[test]
fn partial_activation_quarantine_repair_and_exact_prefix_accounting() {
    for mode in MODES {
        let f = Mock::new(P);
        fixture(
            &f,
            mode,
            8,
            VmOptions {
                max_batch_pages: 3,
                ..VmOptions::default()
            },
            |s| {
                f.fail(1, 1, 2);
                assert!(matches!(
                    s.try_acquire(request(7 * P, 1)),
                    Err(SourceError::Backend { code: 2, .. })
                ));
                check(s, &[C, C, C, C, Q, Q, R, R]);
                assert_eq!(
                    s.last_failure(),
                    Some(BatchFailure {
                        operation: VmOperation::Commit,
                        start: 3,
                        attempted_pages: 3,
                        completed_pages: 4,
                        uncertain_pages: 2,
                        bounds: CommitBounds {
                            lower: 4 * P,
                            upper: 6 * P
                        }
                    })
                );
                let mut empty = InspectOutput::new(&mut [], &mut []).expect("empty");
                s.inspect(&mut empty, None);
                assert!(empty.report().nodes_truncated());
                let mut nodes = [None; 1];
                let mut counters = [None; 2];
                let mut out = InspectOutput::new(&mut nodes, &mut counters).expect("short output");
                s.inspect(&mut out, None);
                assert!(out.report().counters_truncated());
                assert_eq!(
                    out.nodes()[0]
                        .expect("node")
                        .stats()
                        .source_committed_bytes(),
                    None
                );
                assert!(matches!(
                    s.try_acquire(request(5 * P, 1)),
                    Err(SourceError::Backend { code: 6, .. })
                ));
                assert!(matches!(
                    s.try_acquire(request(9 * P, 1)),
                    Err(SourceError::Exhausted)
                ));
                let a = s.try_acquire(request(P, 1)).expect("existing C");
                let b = s.try_acquire(request(2 * P, 1)).expect("existing C");
                // SAFETY: This byte remains in the live lease a through all repairs.
                unsafe { a.base().as_ptr().write(0xa6) };
                assert_eq!(f.calls().len(), 2);
                assert_eq!(
                    s.try_decommit_free(usize::MAX)
                        .expect("discard")
                        .bytes_decommitted(),
                    P
                );
                assert_eq!(f.calls().last(), Some(&(false, 3..4)));
                check(s, &[L, L, L, R, Q, Q, R, R]);
                f.fail(0, 1, 1);
                let fail = s.try_repair(1..7, ALL).expect_err("repair failure");
                assert_eq!(fail.completed.completed_pages, 1);
                check(s, &[L, L, L, R, C, Q, R, R]);
                assert!(s.try_repair(2..9, ALL).is_err());
                assert_eq!(
                    s.try_repair(5..6, ALL).expect("repaired").completed_pages,
                    1
                );
                check(s, &[L, L, L, R, C, C, R, R]);
                // SAFETY: Lease a was never returned during repair.
                assert_eq!(unsafe { a.base().as_ptr().read() }, 0xa6);
                release(s, a);
                release(s, b);
                f.fail(1, 1, 1);
                let e = s
                    .try_decommit_free(usize::MAX)
                    .expect_err("partly discarded");
                assert_eq!(e.completed().bytes_decommitted(), 4 * P);
                assert_eq!(e.completed().committed_bytes_remaining(), None);
                #[cfg(feature = "diagnostics")]
                {
                    let activity = s.activity();
                    assert_eq!(activity.commits, 2);
                    assert_eq!(activity.decommits, 3);
                    assert_eq!(activity.repairs, 2);
                    assert_eq!(activity.failures, 3);
                    assert_eq!(activity.isolated, 3);
                    assert_eq!(activity.repaired, 2);
                    assert_eq!(activity.peak_quarantined, 2);
                    assert_eq!(activity.peak_free, 5);
                    assert!(!activity.saturated);
                }
                check(s, &[R, R, R, R, R, Q, R, R]);
            },
        );
    }
}

#[test]
fn each_failed_batch_is_retained_or_isolated_without_publishing_a_lease() {
    for mode in MODES {
        for b in [1, 2, 4] {
            for which in 0..3 {
                for unknown in [0, b] {
                    let f = Mock::new(P);
                    let n = 3 * b;
                    fixture(
                        &f,
                        mode,
                        n,
                        VmOptions {
                            max_batch_pages: b,
                            ..VmOptions::default()
                        },
                        |s| {
                            let mut states = vec![R; n];
                            f.fail(which, 0, unknown);
                            assert!(s.try_acquire(request(P * n, 1)).is_err());
                            states[..which * b].fill(C);
                            states[which * b..which * b + unknown].fill(Q);
                            check(s, &states);
                            assert_eq!(s.active_leases(), 0);
                            s.try_repair(0..n, ALL).expect("repair");
                            let extent = s.try_acquire(request(P * n, 1)).expect("retry");
                            let before = f.calls().len();
                            release(s, extent);
                            assert_eq!(f.calls().len(), before);
                            f.fail(which, 0, unknown);
                            let error = s.try_decommit_free(usize::MAX).expect_err("fault");
                            assert_eq!(error.completed().bytes_decommitted(), which * b * P);
                            states.fill(C);
                            states[..which * b].fill(R);
                            states[which * b..which * b + unknown].fill(Q);
                            check(s, &states);
                            if unknown != 0 {
                                let leased = s.try_acquire(request(P * n, 1));
                                assert!(matches!(
                                    leased,
                                    Err(SourceError::Backend { code: 6, .. })
                                ));
                            }
                        },
                    );
                }
            }
        }
    }
}

#[test]
fn committed_islands_and_adjacent_leases_do_not_merge_backend_calls() {
    for mode in MODES {
        let f = Mock::new(P);
        fixture(
            &f,
            mode,
            7,
            VmOptions {
                max_batch_pages: 2,
                ..VmOptions::default()
            },
            |s| {
                let a = s.try_acquire(request(2 * P, 1)).expect("a");
                let b = s.try_acquire(request(P, 1)).expect("b");
                let c = s.try_acquire(request(3 * P, 1)).expect("c");
                let d = s.try_acquire(request(P, 1)).expect("d");
                release(s, a);
                release(s, c);
                let report = s.try_decommit_free(usize::MAX).expect("islands");
                assert_eq!(report.backend_calls(), 3);
                release(s, b);
                release(s, d);
                check(s, &[R, R, C, R, R, R, C]);
                f.fail(1, 0, 2);
                assert!(s.try_acquire(request(7 * P, 1)).is_err());
                check(s, &[C, C, C, Q, Q, R, C]);
                let history = f.calls();
                assert_eq!(&history[history.len() - 2..], &[(true, 0..2), (true, 3..5)]);
                s.try_repair(0..7, ALL).expect("repair");
                let whole = s.try_acquire(request(7 * P, 1)).expect("mixed");
                assert_eq!(f.calls().last(), Some(&(true, 5..6)));
                release(s, whole);
                let report = s.try_decommit_free(4 * P + 1).expect("rounding");
                assert_eq!(report.bytes_decommitted(), 5 * P);
                assert_eq!(report.backend_calls(), 3);
            },
        );
    }
}

#[test]
fn watermarks_bounded_scan_wraparound_and_failure_cursor() {
    let options = VmOptions {
        max_batch_pages: 3,
        purge: PurgePolicy::Watermarks { low: 1, high: 4 },
    };
    for mode in MODES {
        let f = Mock::new(P);
        fixture(&f, mode, 67, options, |s| {
            let a = s.try_acquire(request(63 * P, 1)).expect("prefix");
            let b = s.try_acquire(request(4 * P, 1)).expect("end");
            release(s, b);
            assert!(s.purge_due());
            let before = f.calls().len();
            for limit in [
                PurgeLimits {
                    max_pages: 0,
                    ..ALL
                },
                PurgeLimits {
                    max_calls: 0,
                    ..ALL
                },
                PurgeLimits {
                    max_checks: 0,
                    ..ALL
                },
            ] {
                let r = s.try_purge_step(limit).expect("zero");
                assert_eq!(r.calls + r.checked_units + r.completed_pages, 0);
            }
            assert_eq!(f.calls().len(), before);
            let max_checks = if mode == VmMode::Flat { 64 } else { 1 };
            let r = s
                .try_purge_step(PurgeLimits { max_checks, ..ALL })
                .expect("last bit");
            assert_eq!(r.checked_units, max_checks);
            assert_eq!(r.next_page, 64);
            assert_eq!(r.completed_pages, 1);
            assert!(s.purge_due());
            f.fail(0, 0, 0);
            let r = s.try_purge_step(ALL).expect_err("failure").completed;
            assert_eq!(r.next_page, 66);
            assert_eq!(r.stop, StepStop::BackendFailure);
            let r = s
                .try_purge_step(PurgeLimits {
                    max_calls: 1,
                    ..ALL
                })
                .expect("last page");
            assert_eq!(r.completed_pages, 1);
            assert_eq!(r.next_page, 0);
            assert_eq!(r.stop, StepStop::BudgetExhausted);
            let r = s.try_purge_step(ALL).expect("low");
            assert_eq!(r.stop, StepStop::BelowLow);
            assert!(!s.purge_due());
            assert_eq!(s.try_purge_step(ALL).expect("idle").stop, StepStop::NotDue);
            assert_eq!(
                s.try_decommit_free(usize::MAX)
                    .expect("manual")
                    .bytes_decommitted(),
                P
            );
            release(s, a);
            assert!(s.purge_due());
            assert_eq!(s.committed_free_pages(), 63);
        });
    }
}

#[test]
fn placement_rebuild_releases_once_and_rebases_alignment_phase() {
    let f = Mock::new(P);
    fixture(&f, VmMode::Runs, 65, VmOptions::default(), |s| {
        assert_eq!(
            s.try_configure_placement(VmPlacement::Preferred(0)),
            Err(VmPlacementError::Backend)
        );
        assert_eq!(
            s.try_configure_placement(VmPlacement::Default),
            Err(VmPlacementError::Backend)
        );
        f.retain.store(true, Relaxed);
        assert!(s.try_reset_placement().is_err());
        assert_eq!(s.mapping_state(), MappingState::Poisoned);
        f.deny.store(true, Relaxed);
        assert!(s.try_reset_placement().is_err());
        assert_eq!(s.mapping_state(), MappingState::VacantAfterReset);
        assert_eq!(s.reserved_bytes(), 0);
        assert!(s.try_acquire(request(P, 1)).is_err());
        assert!(s.try_configure_placement(VmPlacement::Default).is_err());
        s.try_reset_placement().expect("reset empty reservation");
        assert_eq!(f.releases.load(Relaxed), 2);
        let a = s
            .try_acquire(request(64 * P, 4 * P))
            .expect("new alignment phase");
        assert_eq!(a.base().addr().get() - f.address.load(Relaxed), P);
        assert_eq!(s.try_close(), Err(VmError::ActiveLeases(1)));
        release(s, a);
        f.retain.store(true, Relaxed);
        assert_eq!(s.try_close(), Err(VmError::Backend(VmOperation::Release)));
        assert_eq!(s.committed_bytes(), Some(64 * P));
    });
    assert_eq!(f.releases.load(Relaxed), 4);
}

#[test]
fn invalid_reservations_and_uncertain_closes_never_retry_stale_addresses() {
    let f = Mock::new(P);
    let mut states = [L; 8];
    let plan = VmPlan::plan(&f, P, VmMode::Flat, VmOptions::default(), &[]);
    f.misalign.store(true, Relaxed);
    f.retain.store(true, Relaxed);
    let Err(mut failed) = VmSource::open(plan, VmMetadata::Flat(&mut states), &f) else {
        panic!("misaligned")
    };
    assert_eq!(failed.cleanup_bytes(), P);
    failed.try_cleanup().expect("known retained");
    drop(failed);
    assert_eq!(states, [L; 8]);
    assert_eq!(f.releases.load(Relaxed), 2);
    f.lose.store(true, Relaxed);
    let mut s = VmSource::open(plan, VmMetadata::Flat(&mut states), &f).expect("open");
    assert_eq!(f.reserve(P), Err(ReserveFailure::Denied));
    let e = s.try_acquire(request(P, P)).expect("lease");
    let VmFinish::Retry {
        mut source,
        error: VmError::ActiveLeases(1),
    } = s.try_into_metadata()
    else {
        panic!("live source")
    };
    release(&mut source, e);
    assert_eq!(source.try_close(), Err(VmError::OwnershipLost));
    assert_eq!(source.committed_bytes(), None);
    assert_eq!(source.commit_bounds(), CommitBounds { lower: 0, upper: P });
    assert!(matches!(
        source.try_acquire(request(1, 1)),
        Err(SourceError::Backend { code: 4, .. })
    ));
    assert_eq!(source.committed_free_pages(), 0);
    assert!(!source.purge_due());
    assert!(source.try_repair(0..1, ALL).is_err());
    assert!(source.try_reset_placement().is_err());
    let VmFinish::Lost {
        metadata: VmMetadata::Flat(table),
        reserved_upper,
        committed_upper,
    } = source.try_into_metadata()
    else {
        panic!("lost")
    };
    assert_eq!(table.len(), 8);
    assert_eq!(reserved_upper, P);
    assert_eq!(committed_upper, P);
    assert_eq!(f.releases.load(Relaxed), 3);
    let mut inactive = VmSource::open(plan, VmMetadata::Flat(table), &f).expect("second mapping");
    f.lose.store(true, Relaxed);
    assert_eq!(inactive.try_close(), Err(VmError::OwnershipLost));
    let err = inactive.try_decommit_free(1).expect_err("unknown");
    assert_eq!(err.error(), VmError::OwnershipLost);
    assert_eq!(err.completed().committed_bytes_remaining(), None);
}

#[test]
fn validated_plans_precede_reservation_and_metadata_mutation() {
    let f = Mock::new(P);
    for bytes in [0, usize::MAX, isize::MAX as usize] {
        assert!(VmPlan::plan(&f, bytes, VmMode::Flat, VmOptions::default(), &[]).is_err());
    }
    for purge in [
        PurgePolicy::Watermarks { low: 3, high: 2 },
        PurgePolicy::Watermarks { low: 1, high: 1 },
        PurgePolicy::Watermarks { low: 0, high: 4 },
    ] {
        assert!(
            VmPlan::plan(
                &f,
                P,
                VmMode::Flat,
                VmOptions {
                    purge,
                    ..VmOptions::default()
                },
                &[]
            )
            .is_err()
        );
    }
    assert!(
        VmPlan::plan(
            &f,
            P,
            VmMode::Bitmap,
            VmOptions {
                max_batch_pages: 0,
                ..VmOptions::default()
            },
            &[]
        )
        .is_err()
    );
    let plan =
        VmPlan::plan(&f, 65 * P, VmMode::Runs, VmOptions::default(), &[4 * P]).expect("plan");
    let mut buf = Storage([MaybeUninit::new(71); 8192]);
    let len = plan.metadata_layout().size();
    for (slice, error) in [
        (
            0..len - 1,
            PageLayoutError::TooSmall {
                required: len,
                supplied: len - 1,
            },
        ),
        (1..1 + len, PageLayoutError::Misaligned),
    ] {
        let Err(e) = VmSource::open(Ok(plan), VmMetadata::Indexed(&mut buf.0[slice]), &f) else {
            panic!("invalid storage")
        };
        assert_eq!(e.error(), VmError::Layout(error));
    }
    let other = Mock::new(16384);
    assert!(VmSource::open(Ok(plan), VmMetadata::Indexed(&mut buf.0), &other).is_err());
    assert_eq!(other.reserves.load(Relaxed), 0);
    assert_eq!(f.reserves.load(Relaxed), 0);
    // SAFETY: All bytes were initialized by the caller before validation.
    assert!(buf.0.iter().all(|v| unsafe { v.assume_init() } == 71));
}

#[cfg(not(miri))]
#[test]
fn contiguous_batch_control_and_hot_reuse() {
    for mode in MODES {
        for b in [1, 16, 256, usize::MAX] {
            let f = Mock::new(P);
            fixture(
                &f,
                mode,
                4096,
                VmOptions {
                    max_batch_pages: b,
                    ..VmOptions::default()
                },
                |s| {
                    let req = request(4096 * P, 1);
                    let a = s.try_acquire(req).expect("activate");
                    let calls = 4096usize.div_ceil(b);
                    assert_eq!(f.calls().len(), calls);
                    release(s, a);
                    let a = s.try_acquire(req).expect("reuse");
                    release(s, a);
                    for target in [0, 0, 0] {
                        assert_eq!(
                            s.try_decommit_free(target).expect("zero").backend_calls(),
                            0
                        )
                    }
                    assert_eq!(f.calls().len(), calls);
                    assert_eq!(
                        s.try_decommit_free(usize::MAX)
                            .expect("purge")
                            .backend_calls(),
                        calls
                    );
                    assert_eq!(f.calls().len(), 2 * calls);
                },
            );
        }
    }
}

/// Independent, page-by-page first-fit and owner oracle. Faults are injected
/// only on a first batch here; multi-batch prefix evidence is tested separately.
#[test]
fn random_leases_faults_reclaim_and_repair_match_linear_model() {
    const N: usize = 131;
    for p in [4096, 16384, 65536] {
        for mode in MODES {
            let f = Mock::new(p);
            fixture(
                &f,
                mode,
                N,
                VmOptions {
                    max_batch_pages: 7,
                    ..VmOptions::default()
                },
                |s| {
                    let mut states = [R; N];
                    let mut owners: Vec<(Range<usize>, Extent)> = Vec::new();
                    let mut x = 0x5df0369u64;
                    let base = f.address.load(Relaxed);
                    for _ in 0..if cfg!(miri) { 24 } else { 2048 } {
                        x = x
                            .wrapping_mul(6364136223846793005)
                            .wrapping_add(1442695040888963407);
                        let r = (x >> 24) as usize;
                        match r % 8 {
                            0 | 1 if !owners.is_empty() => {
                                let (span, extent) = owners.swap_remove((r >> 6) % owners.len());
                                release(s, extent);
                                states[span].fill(C);
                            }
                            2 => {
                                let target = [0, 1, p - 1, p, p + 1, usize::MAX][(r >> 4) % 6];
                                let mut left = target.div_ceil(p);
                                let mut pages = 0;
                                for page in &mut states {
                                    if left != 0 && *page == C {
                                        *page = R;
                                        left -= 1;
                                        pages += 1
                                    }
                                }
                                let report = s.try_decommit_free(target).expect("ordinary discard");
                                assert_eq!(report.bytes_decommitted(), pages * p);
                            }
                            3 => {
                                let start = (r >> 7) % N;
                                let end = (start + 32).min(N);
                                let mut done = 0;
                                for page in &mut states[start..end] {
                                    if *page == Q {
                                        *page = C;
                                        done += 1
                                    }
                                }
                                assert_eq!(
                                    s.try_repair(start..end, ALL)
                                        .expect("restore")
                                        .completed_pages,
                                    done
                                );
                            }
                            _ => {
                                let span = 1 + (r >> 5) % 29;
                                let alignment = [1, p / 2, p, 2 * p, 4 * p, 8 * p, 16 * p, 32 * p]
                                    [(r >> 11) % 8];
                                let req = request(span * p - 1, alignment);
                                let fit = |ignore_q: bool| {
                                    (0..=N - span).find(|&start| {
                                        (base + start * p).is_multiple_of(alignment)
                                            && states[start..start + span]
                                                .iter()
                                                .all(|&item| item != L && (ignore_q || item != Q))
                                    })
                                };
                                if let Some(start) = fit(false) {
                                    let range = start..start + span;
                                    if let Some(first) = range.clone().find(|&i| states[i] == R)
                                        && (r >> 21).is_multiple_of(7)
                                    {
                                        f.fail(0, 0, 1);
                                        assert!(matches!(
                                            s.try_acquire(req),
                                            Err(SourceError::Backend { code: 2, .. })
                                        ));
                                        states[first] = Q;
                                    } else {
                                        let extent = s.try_acquire(req).expect("first-fit lease");
                                        assert_eq!(extent.base().addr().get(), base + start * p);
                                        assert_eq!(extent.len(), span * p);
                                        states[range.clone()].fill(L);
                                        owners.push((range, extent));
                                    }
                                } else if fit(true).is_some() {
                                    assert!(matches!(
                                        s.try_acquire(req),
                                        Err(SourceError::Backend { code: 6, .. })
                                    ));
                                } else {
                                    assert!(matches!(
                                        s.try_acquire(req),
                                        Err(SourceError::Exhausted)
                                    ));
                                }
                            }
                        }
                        assert_eq!(s.active_leases(), owners.len());
                        check(s, &states);
                    }
                    for (_, extent) in owners {
                        release(s, extent)
                    }
                },
            );
        }
    }
}
