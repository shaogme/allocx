use core::{
    cell::Cell,
    mem::size_of,
    sync::atomic::{AtomicUsize, Ordering},
};
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx_bench::HostSystem;
use allocx_core::{TryFromIterIn, TryMapIn};
use allocx_testkit::GrantRecorder;
use allocx_thinvec::{GrantPolicy, Growth, MapBuildError, ReserveError, ReservePolicy, ThinVec};

#[repr(align(64))]
struct Aligned(u8);

struct CountDrop<'a>(&'a Cell<usize>);

impl Drop for CountDrop<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

#[test]
fn preflight_includes_aligned_header_and_reserves_for_length_not_capacity() {
    let mut source = ThinVec::try_with_capacity_in(64, HostSystem).expect("source");
    for n in [3, 4] {
        source.try_push_reserved(n).expect("source slot");
    }
    let dst = GrantRecorder::<_, 1>::new(HostSystem);
    let payload = source.len() * size_of::<Aligned>();
    let too_short =
        ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: payload });
    let refuse = source.try_map_with_policy_in(&dst, too_short, |_| -> Result<Aligned, ()> {
        panic!("must reserve before mapping")
    });
    assert!(
        matches!(refuse, Err(MapBuildError::Reserve(ReserveError::GrantCeilingTooSmall {requested_bytes, max_bytes})) if requested_bytes > payload && max_bytes == payload)
    );
    assert_eq!(dst.generation(), 0);
    let mapped = TryMapIn::try_map_in(&source, &dst, |n| Ok::<_, ()>(Aligned(*n))).expect("map");
    assert_eq!(
        dst.last_goal().expect("goal").ceiling(),
        isize::MAX as usize
    );
    assert_eq!(mapped.requested_capacity(), 2);
    assert!(mapped.requested_bytes() > payload);
    assert!(mapped.iter().map(|x| x.0).eq([3, 4]));
    assert!(mapped.as_ptr().is_aligned());
    assert_eq!((dst.generation(), dst.resizes()), (1, 0));
    drop(mapped);
    assert_eq!((dst.live(), dst.mismatches()), (0, 0));
}

#[test]
fn map_error_or_unwind_drops_only_completed_prefix_and_its_block() {
    let source = ThinVec::try_from_iter_in(0..4usize, HostSystem)
        .ok()
        .expect("source");
    for fail in 0..4 {
        for unwind in [false, true] {
            let calls = Cell::new(0);
            let drops = Cell::new(0);
            let dst = GrantRecorder::<_, 1>::new(HostSystem);
            let result = catch_unwind(AssertUnwindSafe(|| {
                source.try_map_in(&dst, |n| {
                    calls.set(calls.get() + 1);
                    if *n == fail {
                        assert!(!unwind, "callback");
                        return Err(*n + 10);
                    }
                    Ok(CountDrop(&drops))
                })
            }));
            if unwind {
                assert!(result.is_err());
            } else {
                assert!(
                    matches!(result, Ok(Err(MapBuildError::Element {index,cause})) if index == fail && cause == fail+10)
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
            assert_eq!(source.as_slice(), [0, 1, 2, 3]);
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
fn empty_and_zst_outputs_need_no_header_block() {
    let dst = GrantRecorder::<_, 1>::new(HostSystem);
    let source = ThinVec::<u8, _>::new_in(HostSystem);
    let empty = source
        .try_map_in(&dst, |_| -> Result<Aligned, ()> { panic!("empty") })
        .expect("map empty");
    assert_eq!(empty.allocation_request(), None);
    let source = ThinVec::try_from_iter_in([(); 5], HostSystem)
        .ok()
        .expect("source");
    let mut count = 0;
    let zst = source
        .try_map_in(&dst, |_| {
            count += 1;
            Ok::<_, ()>(Zst)
        })
        .expect("map ZST");
    assert_eq!((zst.len(), count), (5, 5));
    assert_eq!(ZST_DROPS.load(Ordering::Relaxed), 0);
    drop(zst);
    assert_eq!(ZST_DROPS.load(Ordering::Relaxed), 5);
    assert_eq!(dst.generation(), 0);
}
