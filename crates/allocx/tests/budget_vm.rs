//! Two real mappings compete at the C cut, never at one shared VM source.
#![cfg(all(
    feature = "vm",
    feature = "shared-book",
    not(miri),
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]

use std::{alloc::Layout, sync::Barrier, thread};

use allocx::{
    core::{AllocRequest, BudgetAxis, BudgetError, Vm},
    quota::{BudgetLimits, SharedBook},
    source::{ExtentSource, SourceError},
    vm::{PageState, VmSource},
};

#[test]
fn two_reservations_share_only_one_activation() {
    let mut probe_table = [PageState::ReservedFree];
    let mut probe = VmSource::try_new(1, &mut probe_table).expect("probe");
    let page = probe.page_size();
    probe.try_close().expect("unmap");
    let book = SharedBook::<2>::new(
        BudgetLimits::unlimited()
            .with_metadata(2)
            .with_reservation(2 * page)
            .with_committed(page),
    );
    let barrier = Barrier::new(2);
    let request = AllocRequest::try_new(Layout::new::<u8>()).expect("byte");
    let worker = || {
        let mut states = [PageState::ReservedFree];
        let source = VmSource::try_new_budgeted(1, &mut states, book.bind::<Vm>().expect("slot"));
        barrier.wait();
        let mut source = match source {
            Ok(vm) => vm,
            Err(error) => {
                barrier.wait();
                panic!("reservation: {error}")
            }
        };
        let result = source.try_acquire_detailed(request);
        // Keep the winner's page charged until both admissions have finished.
        barrier.wait();
        match result {
            Ok(extent) => {
                assert_eq!(source.committed_bytes(), Some(page));
                // SAFETY: The complete lease is unused and belongs to this VM source.
                unsafe { source.release_extent(extent) };
                true
            }
            Err(error) => {
                assert_eq!(error.error(), SourceError::QuotaExceeded);
                assert!(matches!(
                    error.budget(),
                    Some(BudgetError::Limit {
                        axis: BudgetAxis::Committed,
                        available: 0,
                        ..
                    })
                ));
                assert_eq!(source.committed_bytes(), Some(0));
                false
            }
        }
    };
    thread::scope(|scope| {
        let first = scope.spawn(worker);
        let second = worker();
        assert_ne!(first.join().expect("worker"), second);
    });
    let snapshot = book.snapshot();
    assert_eq!(snapshot.reservation().peak_held, 2 * page);
    assert_eq!(snapshot.committed().peak_held, page);
    assert_eq!(snapshot.committed().rejected, 1);
    book.stop_admission();
    assert!(book.is_drained());
}
