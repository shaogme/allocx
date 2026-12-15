#[cfg(any(not(miri), feature = "managed-retire"))]
use core::alloc::Layout;
use core::ptr::NonNull;
use std::alloc::{alloc, dealloc};

use allocx_core::{AllocError, AllocRequest, Allocate, Release};

#[cfg(any(not(miri), feature = "managed-retire"))]
use super::{CacheBudget, CachePolicy, ThreadCacheClass};
#[cfg(feature = "managed-retire")]
use super::{OwnerRegistry, ReapBudget, ThreadCacheStorage};
#[cfg(not(miri))]
use super::{
    WorkBudget,
    retention::{Local, Retention},
};

pub(super) struct System;

// SAFETY: Exact nonzero host allocation and deallocation are paired.
unsafe impl Allocate for System {
    fn try_allocate(&self, r: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: The request is a nonzero checked layout.
        NonNull::new(unsafe { alloc(*r.layout()) }).ok_or_else(AllocError::exhausted)
    }
}
// SAFETY: The caller must supply the same live block and original layout.
unsafe impl Release for System {
    unsafe fn release(&self, p: NonNull<u8>, r: AllocRequest) {
        // SAFETY: Returns this uniquely held block to its original host allocator.
        unsafe { dealloc(p.as_ptr(), *r.layout()) };
    }
}

#[cfg(any(not(miri), feature = "managed-retire"))]
fn class(size: usize, align: usize) -> ThreadCacheClass {
    ThreadCacheClass::try_new(Layout::from_size_align(size, align).expect("layout")).expect("class")
}

#[cfg(feature = "managed-retire")]
#[test]
fn handoff_drains_exactly_once() {
    static STORAGE: ThreadCacheStorage<System, 1, 3> = ThreadCacheStorage::new();
    static OWNERS: OwnerRegistry<System, 1, 3, 1> = OwnerRegistry::new();
    let c = class(73, 128);
    let bytes = c.storage_request().layout().size();
    let budget = CacheBudget {
        block_bytes: bytes * 4,
        class_bytes: [bytes * 4],
        low_bytes: 0,
        high_bytes: bytes * 4,
    };
    let policy = CachePolicy {
        managed: true,
        credit_batch: 3,
        ..Default::default()
    };
    let cache = STORAGE
        .try_init_in(&System, [c], &OWNERS, Some(budget), policy)
        .expect("init");
    let tag = cache.try_register_current_thread().expect("worker").tag;
    let request = c.request();
    let late = cache.try_allocate(request).expect("customer");
    let p = cache.try_allocate(request).expect("return");
    // SAFETY: These are two distinct, live normalized allocations.
    unsafe {
        late.as_ptr().write(7);
        late.as_ptr().add(72).write(19);
        cache.release(p, request);
    }
    assert_eq!(cache.snapshot().charged_bytes, Some(3 * bytes));
    cache.handoff_current_thread().expect("owner");
    let work = ReapBudget {
        slots: 1,
        classes: 1,
        blocks: 1,
    };
    drop(
        cache
            .reap_retired(work)
            .expect("first")
            .work
            .expect("ready"),
    );
    let finished = cache
        .reap_retired(work)
        .expect("again")
        .work
        .expect("second claim")
        .finish();
    assert_eq!((finished.bytes, finished.credit_bytes), (bytes, 2 * bytes));
    assert!(finished.complete);
    assert!(cache.reap_retired(work).expect("empty").work.is_none());
    assert_ne!(cache.try_register_current_thread().expect("reuse").tag, tag);
    // SAFETY: The handed-off registration no longer retains this live block.
    unsafe {
        assert_eq!(late.as_ptr().read(), 7);
        assert_eq!(late.as_ptr().add(72).read(), 19);
        cache.release(late, request);
    }
    assert_eq!(cache.retire_current_thread().expect("detach").blocks, 0);
    assert_eq!(cache.snapshot().charged_bytes, Some(0));
}

#[cfg(not(miri))]
#[test]
fn small_tables_exhaustive_three_step_two_class_traces() {
    fn run<const S: usize, const N: usize>() {
        let classes = [class(8, 8), class(23, 16)];
        let [x, y] = classes.map(|c| c.storage_request().layout().size());
        // All three-step traces of fill/allocate-release for both classes on N
        // contexts. Verify at each quiescent point, then flush all owners.
        for limit in [0, x - 1, x, x + y + 1, 4 * y] {
            let mut budget = CacheBudget {
                block_bytes: limit,
                class_bytes: [x + 1, 2 * y],
                low_bytes: 0,
                high_bytes: limit,
            };
            if limit > 0 {
                budget.low_bytes = limit / 3;
            }
            let policy = CachePolicy {
                credit_batch: 2,
                refill: 1,
                flush_batch: 1,
                #[cfg(feature = "managed-retire")]
                managed: false,
            };
            for mut trace in 0..(4 * N).pow(3) {
                let r = Retention::<System, 2, S>::new(&System, classes, Some(budget), policy);
                let tables = [const { Local::<2, S>::new() }; N];
                for _ in 0..3 {
                    let step = trace % (4 * N);
                    trace /= 4 * N;
                    let i = step % 2;
                    let id = step / 4;
                    let local = &tables[id];
                    if step % 4 < 2 {
                        r.prefill(local, i, 2);
                    } else {
                        let request = classes[i].request();
                        let ptr = r
                            .allocate(request, Some((local, id + 1)))
                            .expect("customer");
                        // SAFETY: Immediate unique return, same registration and request.
                        unsafe { r.release(ptr, request, Some((local, id + 1))) };
                    }
                    let snap = r.snapshot();
                    assert!(snap.cached_blocks.iter().all(|n| *n <= N * S));
                    let g = snap.charged_bytes.expect("enabled");
                    assert!(g <= limit);
                    assert_eq!(g, snap.class_charged.iter().sum());
                    assert_eq!(g, snap.retained_bytes + snap.credit_bytes);
                    assert_eq!(
                        snap.retained_bytes,
                        snap.cached_blocks[0] * x + snap.cached_blocks[1] * y
                    );
                    for (k, max) in snap.class_charged.into_iter().zip(budget.class_bytes) {
                        assert!(k <= max);
                    }
                    assert!(!snap.faulted);
                }
                r.request_reclaim();
                for local in &tables {
                    r.poll(
                        local,
                        WorkBudget {
                            classes: 1,
                            blocks: 1,
                        },
                    );
                    assert!(r.flush_all(local).complete);
                }
                assert_eq!(r.snapshot().charged_bytes, Some(0));
                assert_eq!(r.snapshot().class_charged, [0, 0]);
            }
        }
    }
    run::<0, 1>();
    run::<0, 2>();
    run::<1, 1>();
    run::<1, 2>();
    run::<2, 1>();
    run::<2, 2>();
}
