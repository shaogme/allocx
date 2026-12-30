#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_core::AllocError;
use allocx_testkit::{GrantFault, GrantRecorder};
use allocx_thinvec::ThinVec;
use core::cell::Cell;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    thread::panicking,
};

struct DropSpy<'a> {
    drops: &'a Cell<usize>,
    during_unwind: &'a Cell<usize>,
}

impl Drop for DropSpy<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
        if panicking() {
            self.during_unwind.set(self.during_unwind.get() + 1);
        }
    }
}

#[test]
fn failed_extend_keeps_only_committed_prefix_and_drops_the_tail_once() {
    let endpoint = GrantRecorder::<_, 1>::new(HostSystem);
    let drops = Cell::new(0);
    let during_unwind = Cell::new(0);
    let item = || DropSpy {
        drops: &drops,
        during_unwind: &during_unwind,
    };
    let mut v = ThinVec::with_capacity_in(2, &endpoint);
    v.reserve(2);
    v.push(item());
    let spare = v.usable_capacity() - v.len();
    assert_eq!(spare, 1);
    endpoint.inject(GrantFault::Refuse(AllocError::exhausted()));
    assert!(catch_unwind(AssertUnwindSafe(|| v.extend([item(), item(), item()]))).is_err());
    assert_eq!((v.len(), drops.get()), (2, 2));
    assert_eq!(
        during_unwind.get(),
        0,
        "rejected item and tail must retire before panic"
    );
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
