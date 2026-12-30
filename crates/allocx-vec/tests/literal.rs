#[cfg(feature = "panic-api")]
use allocx_vec::vec as checked_vec;

use core::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx_core::AllocError;
use allocx_testkit::{GrantFault, GrantRecorder, ModelAllocator, ModelConfig};
use allocx_vec::{Vec, try_vec};

fn alloc() -> GrantRecorder<ModelAllocator> {
    GrantRecorder::new(
        ModelAllocator::new(ModelConfig {
            region_bytes: 2048,
            max_alignment: 64,
            max_metadata_records: 8,
        })
        .expect("fixture"),
    )
}

struct NonClone(u32);

#[test]
fn list_reserves_once_before_evaluating_user_code_and_drops_early_exits() {
    let a = alloc();
    let step = Cell::new(0);
    let item = |n| {
        assert_eq!(a.generation(), 1);
        assert_eq!(step.replace(n), n - 1);
        NonClone(n)
    };
    let v = try_vec![in { assert_eq!(step.replace(1), 0); &a }; item(2), item(3),].expect("fits");
    assert_eq!(v.iter().map(|v| v.0).sum::<u32>(), 5);
    assert_eq!(a.resizes(), 0);
    drop(v);
    a.inject(GrantFault::Refuse(AllocError::exhausted()));
    let rejected = try_vec![in &a; item(2), item(3)];
    assert!(rejected.is_err());
    assert_eq!(step.get(), 3);
    assert_eq!(a.live(), 0);
    fn early(a: &GrantRecorder<ModelAllocator>, stop: bool) -> Option<usize> {
        let values = try_vec![in a; 1u8, if stop { return Some(7) } else { 0 }, None::<u8>?];
        values.ok().map(|v| v.len())
    }
    assert_eq!(early(&a, true), Some(7));
    assert_eq!(early(&a, false), None);
    assert_eq!(a.live(), 0);
    assert_eq!(a.mismatches(), 0);
}

struct Count<'a> {
    clones: &'a Cell<usize>,
    drops: &'a Cell<usize>,
    stop: usize,
}

impl Clone for Count<'_> {
    fn clone(&self) -> Self {
        self.clones.set(self.clones.get() + 1);
        assert_ne!(self.clones.get(), self.stop, "clone panic");
        Self {
            clones: self.clones,
            drops: self.drops,
            stop: self.stop,
        }
    }
}

impl Drop for Count<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

#[test]
fn repeat_evaluation_and_unwind_keep_exact_ownership() {
    let a = alloc();
    for [n, failure, stop, clones, drops] in [
        [0, 0, 99, 0, 1],
        [1, 0, 99, 0, 1],
        [4, 0, 99, 3, 4],
        [3, 1, 99, 0, 1],
        [4, 0, 2, 2, 2],
    ] {
        let fail = failure != 0;
        let c = Cell::new(0);
        let d = Cell::new(0);
        let pos = Cell::new(0);
        if fail {
            a.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
        }
        let r = catch_unwind(AssertUnwindSafe(|| {
            let out = try_vec![in { assert_eq!(pos.replace(1),0); &a };
                {assert_eq!(pos.replace(2),1); Count{clones:&c,drops:&d,stop}};
                {assert_eq!(pos.replace(3),2); n}];
            assert_eq!(out.is_err(), fail);
            if let Ok(v) = out {
                assert_eq!(v.len(), n);
            }
        }));
        assert_eq!(r.is_err(), stop == 2);
        assert_eq!([pos.get(), c.get(), d.get()], [3, clones, drops]);
        assert_eq!(a.live(), 0);
    }
    assert!(try_vec![in &a; 1u64; usize::MAX].is_err());
    assert_eq!(a.mismatches(), 0);
}

#[test]
fn empty_and_zero_sized_lists_issue_no_ticket() {
    let a = alloc();
    let empty: Vec<u32, _> = try_vec![in &a;].expect("empty");
    let zst = try_vec![in &a; ();23].expect("zst");
    assert!(empty.is_empty());
    assert_eq!(zst.len(), 23);
    assert_eq!(a.generation(), 0);
}

#[cfg(feature = "panic-api")]
#[test]
fn report_wrapper_preserves_literal_evaluation_and_reports_operation() {
    assert_eq!(checked_vec![in &alloc(); 8u8; 2].as_slice(), &[8, 8]);
    let a = alloc();
    let seen = Cell::new(0);
    a.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
    let err = catch_unwind(AssertUnwindSafe(|| {
        let _ = checked_vec![in &a; { seen.set(1); 3u32 }, { seen.set(2); 7 }];
    }))
    .expect_err("refused before first element");
    let message = err.downcast_ref::<String>().expect("formatted panic");
    assert!(message.contains("vec!"));
    assert!(message.contains("quota-exceeded"));
    assert_eq!(seen.get(), 0);
    let clones = Cell::new(0);
    let drops = Cell::new(0);
    for n in [0, 4] {
        let out =
            checked_vec![in &a; Count { clones: &clones, drops: &drops, stop: usize::MAX }; n];
        assert_eq!(out.len(), n);
    }
    assert_eq!([clones.get(), drops.get(), a.live()], [3, 5, 0]);
}
