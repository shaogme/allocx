use core::{
    cell::Cell,
    sync::atomic::{AtomicUsize, Ordering},
};
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx_bench::HostSystem;
use allocx_core::{AllocError, ReserveError, TryMapIn, typed::ReservePolicy};
use allocx_deque::{MapBuildError, VecDeque};
use allocx_testkit::{GrantFault, GrantRecorder};

struct Item(u8);

#[repr(align(64))]
struct Weighted<'a>(u8, &'a Cell<usize>);

impl Drop for Weighted<'_> {
    fn drop(&mut self) {
        self.1.set(self.1.get() + 1);
    }
}

fn wrapped() -> VecDeque<Item, HostSystem> {
    let mut d = VecDeque::try_with_capacity_in(4, HostSystem).expect("four slots");
    for n in 0..4 {
        assert!(d.try_push_back(Item(n)).is_ok());
    }
    for n in 4..6 {
        d.pop_front().expect("front");
        assert!(d.try_push_back(Item(n)).is_ok());
    }
    d
}

#[test]
fn mapping_a_wrapped_source_uses_logical_order_and_never_reissues() {
    let source = wrapped();
    let old_front = source.get(0).expect("front") as *const Item;
    let dst = GrantRecorder::<_, 1>::new(HostSystem);
    let drops = Cell::new(0);
    dst.inject(GrantFault::Refuse(AllocError::exhausted()));
    let fail = source.try_map_in(&dst, |_| -> Result<Weighted<'_>, ()> {
        panic!("must reserve before mapping")
    });
    assert!(
        matches!(fail, Err(MapBuildError::Reserve(ReserveError::Alloc(e))) if e==AllocError::exhausted())
    );
    let out = TryMapIn::try_map_with_policy_in(&source, &dst, ReservePolicy::exact(), |item| {
        Ok::<_, ()>(Weighted(item.0, &drops))
    })
    .expect("map");
    assert!(out.iter().map(|a| a.0).eq([2, 3, 4, 5]));
    assert_eq!(out.requested_capacity(), 4);
    assert_eq!(out.requested_bytes(), out.granted_bytes());
    assert!(out.iter().all(|v| (v as *const Weighted<'_>).is_aligned()));
    assert_eq!(source.get(0).expect("front") as *const Item, old_front);
    assert_eq!((dst.generation(), dst.resizes()), (1, 0));
    drop(out);
    assert_eq!([drops.get(), dst.live(), dst.mismatches()], [4, 0, 0]);
}

#[test]
fn rejected_or_panicking_callback_stops_at_logical_index_and_drops_prefix() {
    let source = wrapped();
    for fail in 0..source.len() {
        for unwind in [false, true] {
            let dst = GrantRecorder::<_, 1>::new(HostSystem);
            let drops = Cell::new(0);
            let calls = Cell::new(0);
            let result = catch_unwind(AssertUnwindSafe(|| {
                source.try_map_in(&dst, |item| {
                    let i = calls.get();
                    calls.set(i + 1);
                    assert_eq!(item.0 as usize, i + 2);
                    if i == fail {
                        assert!(!unwind, "callback");
                        return Err(item.0);
                    }
                    Ok(Weighted(item.0, &drops))
                })
            }));
            if unwind {
                assert!(result.is_err());
            } else {
                assert!(
                    matches!(result,Ok(Err(MapBuildError::Element{index,cause})) if index==fail && cause as usize == fail+2)
                );
            }
            assert_eq!((calls.get(), drops.get()), (fail + 1, fail));
            assert_eq!(
                [
                    dst.live(),
                    dst.mismatches(),
                    dst.generation(),
                    dst.resizes()
                ],
                [0, 0, 1, 0]
            );
            assert!(source.iter().map(|a| a.0).eq([2, 3, 4, 5]));
        }
    }
}

static ZST_DROPS: AtomicUsize = AtomicUsize::new(0);

struct Zst;

impl Drop for Zst {
    fn drop(&mut self) {
        ZST_DROPS.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn mapping_no_bytes_still_respects_logical_item_count() {
    let mut source = VecDeque::new_in(HostSystem);
    let dst = GrantRecorder::<_, 1>::new(HostSystem);
    let empty = source
        .try_map_in(&dst, |_: &()| -> Result<Item, ()> { panic!("empty") })
        .expect("empty");
    assert!(empty.is_empty());
    source.try_extend_from_slice(&[(); 3]).expect("three ZSTs");
    let mut count = 0;
    let out = source
        .try_map_in(&dst, |_| {
            count += 1;
            Ok::<_, ()>(Zst)
        })
        .expect("ZST");
    assert_eq!((out.len(), count), (3, 3));
    assert_eq!(ZST_DROPS.load(Ordering::Relaxed), 0);
    drop(out);
    assert_eq!(ZST_DROPS.load(Ordering::Relaxed), 3);
    assert_eq!(dst.generation(), 0);
}
