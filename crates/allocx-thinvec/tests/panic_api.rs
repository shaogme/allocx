#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_core::AllocError;
use allocx_testkit::{GrantFault, GrantRecorder};
use allocx_thinvec::ThinVec;
use core::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

struct DropSpy<'a>(&'a Cell<usize>);

impl Drop for DropSpy<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

#[test]
fn failed_extend_keeps_only_committed_prefix_and_drops_the_tail_once() {
    let endpoint = GrantRecorder::<_, 1>::new(HostSystem);
    let drops = Cell::new(0);
    let mut v = ThinVec::with_capacity_in(2, &endpoint);
    v.reserve(2);
    v.push(DropSpy(&drops));
    let spare = v.usable_capacity() - v.len();
    assert_eq!(spare, 1);
    endpoint.inject(GrantFault::Refuse(AllocError::exhausted()));
    assert!(
        catch_unwind(AssertUnwindSafe(|| v.extend([
            DropSpy(&drops),
            DropSpy(&drops),
            DropSpy(&drops)
        ])))
        .is_err()
    );
    assert_eq!((v.len(), drops.get()), (2, 2));
    drop(v);
    assert_eq!(
        [drops.get(), endpoint.live(), endpoint.mismatches()],
        [4, 0, 0]
    );
}

#[test]
fn zst_collection_preserves_logical_length_and_callback_unwind_prefix() {
    let mut v: ThinVec<(), HostSystem> = [(); 3].into_iter().collect();
    let work = catch_unwind(AssertUnwindSafe(|| {
        v.extend((0..4).map(|i| {
            assert_ne!(i, 2, "iterator callback");
        }))
    }));
    assert!(work.is_err());
    assert_eq!(v.len(), 5);
}
