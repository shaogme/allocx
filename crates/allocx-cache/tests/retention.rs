#![cfg(feature = "thread-local")]

use std::{
    alloc::{Layout, alloc, dealloc},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::{NonNull, eq},
    sync::{
        Barrier, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};

use allocx_cache::{
    CacheBudget, CacheConfig, CachePolicy, ContextError, OwnerRegistry, ThreadCacheClass,
    ThreadCacheInitError, ThreadCacheStorage, ThreadCacheTableError, WorkBudget,
};
use allocx_core::{AllocError, AllocGoal, AllocRequest, Allocate, LiveBlock, Release, ResizeRange};

#[cfg(feature = "managed-retire")]
use allocx_cache::ReapBudget;
#[cfg(feature = "managed-retire")]
use std::mem::forget;

type Records = [Option<(usize, Layout)>; 64];

// The upstream registry is deliberately distinct from the cache's. No allocation
// or panic on its release path, even if a test discovers a mismatched domain.
struct Tracker {
    live: Mutex<Records>,
    calls: AtomicUsize,
    returned: AtomicUsize,
    fail: AtomicUsize,
    unwind: AtomicUsize,
    invalid: AtomicBool,
    slow: AtomicBool,
    wait: Barrier,
}

impl Tracker {
    const fn new() -> Self {
        Self {
            live: Mutex::new([None; 64]),
            calls: AtomicUsize::new(0),
            returned: AtomicUsize::new(0),
            fail: AtomicUsize::new(0),
            unwind: AtomicUsize::new(0),
            invalid: AtomicBool::new(false),
            slow: AtomicBool::new(false),
            wait: Barrier::new(2),
        }
    }

    fn inject_unwind(&self, nth: usize) {
        assert_ne!(self.unwind.load(Ordering::Relaxed), nth, "injected unwind");
    }

    fn verify(&self, expected: usize) {
        assert!(!self.invalid.load(Ordering::Relaxed));
        assert_eq!(
            self.live.lock().expect("tracker").iter().flatten().count(),
            expected
        );
    }
}

// SAFETY: The system allocator receives the exact layout; failures do not create ownership.
unsafe impl Allocate for Tracker {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        let nth = self.calls.fetch_add(1, Ordering::Relaxed) + 1;
        if self.fail.load(Ordering::Relaxed) == nth {
            return Err(AllocError::exhausted());
        }
        self.inject_unwind(nth);
        let mut table = self.live.lock().expect("tracker");
        let entry = table
            .iter_mut()
            .find(|e| e.is_none())
            .ok_or_else(AllocError::exhausted)?;
        // SAFETY: AllocRequest is nonzero and layout-checked.
        let pointer =
            NonNull::new(unsafe { alloc(*request.layout()) }).ok_or_else(AllocError::exhausted)?;
        *entry = Some((pointer.addr().get(), *request.layout()));
        // SAFETY: The exact exclusive heap block is independently tracked.
        Ok(unsafe { LiveBlock::issue(pointer, goal, request.layout().size()) })
    }
}

// SAFETY: Each record is consumed once, and the exact original pointer and layout are used.
unsafe impl Release for Tracker {
    unsafe fn release(&self, block: LiveBlock) {
        let request = block.request();
        let pointer = block.pointer();
        if self.slow.swap(false, Ordering::SeqCst) {
            self.wait.wait();
            self.wait.wait();
        }
        let mut records = self.live.lock().unwrap_or_else(|e| e.into_inner());
        let Some(record) = records
            .iter_mut()
            .find(|e| **e == Some((pointer.addr().get(), *request.layout())))
        else {
            self.invalid.store(true, Ordering::Relaxed);
            return;
        };
        *record = None;
        self.returned.fetch_add(1, Ordering::Relaxed);
        // SAFETY: This record was created by alloc and exactly matches this return.
        unsafe {
            dealloc(pointer.as_ptr(), *request.layout());
        }
    }
}

fn class(size: usize, align: usize) -> ThreadCacheClass {
    ThreadCacheClass::try_new(Layout::from_size_align(size, align).expect("layout")).expect("class")
}

fn bytes(value: ThreadCacheClass) -> usize {
    value.storage_request().layout().size()
}

fn budget<const C: usize>(total: usize) -> CacheBudget<C> {
    CacheBudget::new(total, [total; C], 0, total)
}

fn pair(cache: &impl Release, req: AllocRequest) {
    let pointer = cache.try_allocate(req.exact()).expect("client allocation");
    // SAFETY: Uniquely owned non-zero allocation, including its last byte.
    unsafe {
        pointer.pointer().as_ptr().write(1);
        pointer
            .pointer()
            .as_ptr()
            .add(req.layout().size() - 1)
            .write(2);
        cache.release(pointer);
    }
}

#[test]
fn validation_is_transactional_and_registry_has_a_single_lease() {
    static A: Tracker = Tracker::new();
    static X: ThreadCacheStorage<Tracker, 2, 2> = ThreadCacheStorage::new();
    static Y: ThreadCacheStorage<Tracker, 2, 2> = ThreadCacheStorage::new();
    static EMPTY: OwnerRegistry<Tracker, 2, 2, 0> = OwnerRegistry::new();
    static P: OwnerRegistry<Tracker, 2, 2, 2> = OwnerRegistry::new();
    static Q: OwnerRegistry<Tracker, 2, 2, 2> = OwnerRegistry::new();
    let small = class(8, 8);
    let large = class(80, 64);
    let classes = [small, large];
    let policy = CachePolicy::default();
    assert_eq!(
        X.try_init_in(
            &A,
            &EMPTY,
            CacheConfig {
                classes,
                budget: None,
                policy
            }
        )
        .err(),
        Some(ThreadCacheInitError::InvalidCapacity)
    );
    assert_eq!(
        X.try_init_in(
            &A,
            &P,
            CacheConfig {
                classes: [large, small],
                budget: None,
                policy
            }
        )
        .err(),
        Some(ThreadCacheInitError::InvalidTable(
            ThreadCacheTableError::UnsortedOrDuplicate
        ))
    );
    let huge = class(isize::MAX as usize / 2, 1);
    assert_eq!(
        X.try_init_in(
            &A,
            &P,
            CacheConfig {
                classes: [small, huge],
                budget: None,
                policy
            }
        )
        .err(),
        Some(ThreadCacheInitError::InvalidTable(
            ThreadCacheTableError::RetainedCapacityOverflow
        ))
    );
    for bad in [
        budget(usize::MAX),
        CacheBudget::new(8, [8; 2], 4, 4),
        CacheBudget::new(6, [6; 2], 0, 7),
    ] {
        assert_eq!(
            X.try_init_in(
                &A,
                &P,
                CacheConfig {
                    classes,
                    budget: Some(bad),
                    policy
                }
            )
            .err(),
            Some(ThreadCacheInitError::InvalidPolicy)
        );
    }
    for bad in [policy.with_credit_batch(0), policy.with_flush_batch(0)] {
        assert_eq!(
            X.try_init_in(
                &A,
                &P,
                CacheConfig {
                    classes,
                    budget: None,
                    policy: bad
                }
            )
            .err(),
            Some(ThreadCacheInitError::InvalidPolicy)
        );
    }
    assert!(X.get().is_none());
    let x = X
        .try_init_in(
            &A,
            &P,
            CacheConfig {
                classes,
                budget: Some(budget(0)),
                policy,
            },
        )
        .expect("first");
    assert!(X.get().is_some_and(|p| eq(p, x)));
    assert_eq!(
        X.try_init_in(
            &A,
            &Q,
            CacheConfig {
                classes,
                budget: None,
                policy
            }
        )
        .err(),
        Some(ThreadCacheInitError::AlreadyInitialized)
    );
    assert_eq!(
        Y.try_init_in(
            &A,
            &P,
            CacheConfig {
                classes,
                budget: None,
                policy
            }
        )
        .err(),
        Some(ThreadCacheInitError::AlreadyLeased)
    );
    assert!(Y.get().is_none());
    let y = Y
        .try_init_in(
            &A,
            &Q,
            CacheConfig {
                classes,
                budget: None,
                policy,
            },
        )
        .expect("rollback");
    for cache in [x, y] {
        cache.try_register_current_thread().expect("register");
        pair(cache, small.request());
    }
    assert_eq!(x.snapshot().charged_bytes, Some(0));
    assert_eq!(x.cached_blocks_current_thread(), 0);
    assert_eq!(y.snapshot().charged_bytes, None);
    assert_eq!(y.cached_blocks_current_thread(), 1);
    for cache in [x, y] {
        cache.retire_current_thread().expect("retire");
    }
    A.verify(0);
}

#[test]
fn bounded_registration_falls_back_and_old_tags_do_not_revive() {
    static A: Tracker = Tracker::new();
    static CELL: ThreadCacheStorage<Tracker, 1, 2> = ThreadCacheStorage::new();
    static ONE: OwnerRegistry<Tracker, 1, 2, 1> = OwnerRegistry::new();
    let c = class(49, 128);
    let req = c.request();
    let cache = CELL
        .try_init_in(
            &A,
            &ONE,
            CacheConfig {
                classes: [c],
                budget: None,
                policy: Default::default(),
            },
        )
        .expect("cache");
    let untagged = cache.try_allocate(req.exact()).expect("bypass");
    let first = cache.try_register_current_thread().expect("register");
    assert!(first.created);
    let duplicate = cache.try_register_current_thread().expect("repeat");
    assert!(!duplicate.created);
    assert_eq!(duplicate.tag, first.tag);
    // SAFETY: This bypass allocation predates the first registration.
    unsafe { cache.release(untagged) };
    assert_eq!(cache.cached_blocks_current_thread(), 0);
    let old = cache.try_allocate(req.exact()).expect("live");
    // SAFETY: The last initialized byte belongs to a live, uniquely held allocation.
    unsafe {
        old.pointer().as_ptr().add(48).write(99);
    }
    thread::spawn(move || {
        assert_eq!(cache.try_register_current_thread(), Err(ContextError::Full));
        pair(cache, req);
        assert_eq!(
            cache.retire_current_thread(),
            Err(ContextError::AlreadyDetached)
        );
    })
    .join()
    .expect("peer");
    assert!(cache.retire_current_thread().expect("detach").complete);
    assert_eq!(
        cache.retire_current_thread(),
        Err(ContextError::AlreadyDetached)
    );
    assert_ne!(
        cache.try_register_current_thread().expect("reuse").tag,
        first.tag
    );
    // SAFETY: Neither retirement nor reuse can take the live customer's ownership.
    unsafe {
        assert_eq!(old.pointer().as_ptr().add(48).read(), 99);
        cache.release(old);
    }
    assert_eq!(cache.cached_blocks_current_thread(), 0);
    assert_eq!(cache.snapshot().foreign_returns, 2);
    assert_eq!(cache.snapshot().tls_fallback, 2);
    cache.retire_current_thread().expect("done");
    A.verify(0);
}

#[test]
fn resize_failure_and_late_success_use_the_original_normalizations() {
    static A: Tracker = Tracker::new();
    static CELL: ThreadCacheStorage<Tracker, 2, 2> = ThreadCacheStorage::new();
    static REG: OwnerRegistry<Tracker, 2, 2, 1> = OwnerRegistry::new();
    let classes = [class(16, 8), class(64, 64)];
    let cache = CELL
        .try_init_in(
            &A,
            &REG,
            CacheConfig {
                classes,
                budget: Some(budget(1024)),
                policy: Default::default(),
            },
        )
        .expect("cache");
    cache.try_register_current_thread().expect("active");
    let [old, new] = classes.map(|c| c.request());
    let mut from = cache.try_allocate(old.exact()).expect("original");
    let ranges = [ResizeRange {
        source_offset: 15,
        destination_offset: 63,
        len: 1,
    }];
    A.fail.store(2, Ordering::Relaxed);
    // SAFETY: Initialized source and checked offsets. Failure preserves the old owner.
    unsafe {
        from.pointer().as_ptr().add(15).write(27);
        assert!(cache.try_resize(&mut from, new.exact(), &ranges).is_err());
        assert_eq!(from.pointer().as_ptr().add(15).read(), 27);
    }
    cache.retire_current_thread().expect("old");
    cache.try_register_current_thread().expect("new");
    // SAFETY: Same live block and copied initialized range. On success only to is owned.
    unsafe {
        cache
            .try_resize(&mut from, new.exact(), &ranges)
            .expect("retry");
        let to = from;
        assert_eq!(to.pointer().as_ptr().add(63).read(), 27);
        assert_eq!(to.pointer().addr().get() % 64, 0);
        cache.release(to);
    }
    assert_eq!(cache.snapshot().cached_blocks, [0, 1]);
    assert_eq!(
        cache.retire_current_thread().expect("final").bytes,
        bytes(classes[1])
    );
    A.verify(0);
}

#[test]
fn failed_and_panicking_speculation_do_not_consume_the_customer_or_extra_credit() {
    static A: Tracker = Tracker::new();
    static CELL: ThreadCacheStorage<Tracker, 1, 4> = ThreadCacheStorage::new();
    static REG: OwnerRegistry<Tracker, 1, 4, 1> = OwnerRegistry::new();
    let c = class(16, 8);
    let size = bytes(c);
    let cache = CELL
        .try_init_in(
            &A,
            &REG,
            CacheConfig {
                classes: [c],
                budget: Some(budget(size * 6)),
                policy: CachePolicy::default().with_refill(3),
            },
        )
        .expect("cache");
    cache.try_register_current_thread().expect("active");
    A.fail.store(3, Ordering::Relaxed);
    let customer = cache
        .try_allocate(c.request().exact())
        .expect("main survives partial refill");
    assert_eq!(cache.snapshot().charged_bytes, Some(size));
    assert_eq!(cache.snapshot().refilled, 1);
    // SAFETY: Only the customer block escaped the allocation.
    unsafe { cache.release(customer) };
    assert_eq!(cache.flush_current_thread(), 2);
    A.verify(0);
    A.unwind.store(6, Ordering::Relaxed);
    assert!(catch_unwind(AssertUnwindSafe(|| cache.try_allocate(c.request().exact()))).is_err());
    // Calls 4/5/6 = main, extra committed, unwind. BlockGuard returns main;
    // the failed reservation rolls back but does not invalidate the first extra.
    A.verify(1);
    assert_eq!(cache.snapshot().charged_bytes, Some(size));
    assert_eq!(cache.snapshot().class_charged, [size]);
    assert_eq!(
        cache
            .retire_current_thread()
            .expect("reusable after unwind")
            .blocks,
        1
    );
    assert_eq!(cache.snapshot().charged_bytes, Some(0));
    A.verify(0);
}

#[test]
fn batch_credits_respect_both_limits_and_manual_reclaim_is_bounded() {
    static A: Tracker = Tracker::new();
    static CELL: ThreadCacheStorage<Tracker, 2, 4> = ThreadCacheStorage::new();
    static REG: OwnerRegistry<Tracker, 2, 4, 1> = OwnerRegistry::new();
    let classes = [class(16, 8), class(80, 64)];
    let [s, t] = classes.map(bytes);
    let limit = 3 * s + 2 * t + 1;
    let b = CacheBudget::new(limit, [3 * s + 1, 4 * t], 0, limit);
    let policy = CachePolicy::default()
        .with_credit_batch(3)
        .with_flush_batch(1);
    let cache = CELL
        .try_init_in(
            &A,
            &REG,
            CacheConfig {
                classes,
                budget: Some(b),
                policy,
            },
        )
        .expect("cache");
    cache.try_register_current_thread().expect("active");
    pair(cache, classes[0].request());
    let snap = cache.snapshot();
    assert_eq!(snap.retained_bytes, s);
    assert_eq!(snap.credit_bytes, 2 * s);
    assert_eq!(snap.charged_bytes, Some(3 * s));
    let calls = snap.budget_attempts;
    pair(cache, classes[0].request());
    assert_eq!(cache.snapshot().budget_attempts, calls);
    assert_eq!(
        cache.prefill_current_thread(2, 1),
        Err(ContextError::InvalidClass)
    );
    assert_eq!(cache.prefill_current_thread(0, 4), Ok(0));
    assert_eq!(cache.prefill_current_thread(1, 4), Ok(2));
    let snap = cache.snapshot();
    assert_eq!(snap.class_charged, [3 * s, 2 * t]);
    assert_ne!(snap.class_rejected[0], 0);
    assert_ne!(snap.rejected, 0);
    assert!(!snap.pressure);
    assert_eq!(cache.request_reclaim(), 1);
    let step = WorkBudget {
        classes: 1,
        blocks: 1,
    };
    let first = cache.poll_current_thread(step).expect("first");
    assert_eq!(first.blocks, 1);
    assert_eq!(first.bytes, s);
    assert_eq!(first.credit_bytes, 2 * s);
    assert!(!first.complete);
    let mut total = 0;
    for _ in 0..3 {
        let r = cache.poll_current_thread(step).expect("progress");
        assert!(r.blocks <= 1);
        total += r.blocks;
    }
    assert_eq!(total, 2);
    assert_eq!(cache.snapshot().charged_bytes, Some(0));
    cache.retire_current_thread().expect("done");
    A.verify(0);
}

#[test]
fn in_flight_returns_are_charged_until_upstream_completion() {
    static A: Tracker = Tracker::new();
    static CELL: ThreadCacheStorage<Tracker, 1, 4> = ThreadCacheStorage::new();
    static REG: OwnerRegistry<Tracker, 1, 4, 2> = OwnerRegistry::new();
    let c = class(24, 8);
    let size = bytes(c);
    let cache = CELL
        .try_init_in(
            &A,
            &REG,
            CacheConfig {
                classes: [c],
                budget: Some(budget(size + 1)),
                policy: Default::default(),
            },
        )
        .expect("cache");
    A.slow.store(true, Ordering::Relaxed);
    let worker = thread::spawn(move || {
        cache.try_register_current_thread().expect("worker");
        pair(cache, c.request());
        cache.retire_current_thread().expect("worker retirement");
    });
    A.wait.wait();
    let snap = cache.snapshot();
    let registration = cache.try_register_current_thread();
    let during = cache.prefill_current_thread(0, 1);
    A.wait.wait();
    worker.join().expect("joined");
    registration.expect("peer");
    assert_eq!(during, Ok(0));
    assert_eq!(snap.returning_bytes, size);
    assert_eq!(snap.retained_bytes, size);
    assert_eq!(snap.charged_bytes, Some(size));
    assert_eq!(snap.cached_blocks, [0]);
    assert_eq!(cache.prefill_current_thread(0, 1), Ok(1));
    cache.retire_current_thread().expect("peer retirement");
    A.verify(0);
}

#[test]
fn pressure_ends_at_low_and_manual_epoch_remains_independent() {
    static A: Tracker = Tracker::new();
    static CELL: ThreadCacheStorage<Tracker, 1, 4> = ThreadCacheStorage::new();
    static REG: OwnerRegistry<Tracker, 1, 4, 1> = OwnerRegistry::new();
    let c = class(8, 8);
    let size = bytes(c);
    let b = CacheBudget::new(4 * size, [4 * size; 1], 2 * size, 3 * size);
    let cache = CELL
        .try_init_in(
            &A,
            &REG,
            CacheConfig {
                classes: [c],
                budget: Some(b),
                policy: Default::default(),
            },
        )
        .expect("cache");
    cache.try_register_current_thread().expect("owner");
    assert_eq!(cache.prefill_current_thread(0, 4), Ok(3));
    assert!(cache.snapshot().pressure);
    assert_eq!(cache.snapshot().pressure_epoch, 1);
    let one = WorkBudget {
        classes: 1,
        blocks: 1,
    };
    assert_eq!(cache.poll_current_thread(one).expect("step").blocks, 1);
    assert!(!cache.snapshot().pressure);
    assert_eq!(cache.poll_current_thread(one).expect("paused").blocks, 0);
    cache.request_reclaim();
    assert_eq!(cache.poll_current_thread(one).expect("manual").blocks, 1);
    assert_eq!(cache.poll_current_thread(one).expect("last").blocks, 1);
    assert_eq!(cache.snapshot().charged_bytes, Some(0));
    cache.retire_current_thread().expect("retire");
    A.verify(0);
}

#[cfg(feature = "managed-retire")]
#[test]
fn only_detached_handoffs_can_be_claimed_and_dropped_tickets_publish_once() {
    static A: Tracker = Tracker::new();
    static CELL: ThreadCacheStorage<Tracker, 1, 4> = ThreadCacheStorage::new();
    static REG: OwnerRegistry<Tracker, 1, 4, 1> = OwnerRegistry::new();
    let c = class(8, 8);
    let size = bytes(c);
    let policy = CachePolicy::default().with_managed(true);
    let cache = CELL
        .try_init_in(
            &A,
            &REG,
            CacheConfig {
                classes: [c],
                budget: Some(budget(size * 4)),
                policy,
            },
        )
        .expect("cache");
    let first = cache.try_register_current_thread().expect("first");
    cache.prefill_current_thread(0, 3).expect("prefill");
    let step = ReapBudget {
        slots: 1,
        classes: 1,
        blocks: 1,
    };
    assert_eq!(cache.reap_retired(step).expect("active").unproven, 1);
    cache.handoff_current_thread().expect("handoff");
    assert_eq!(cache.try_register_current_thread(), Err(ContextError::Full));
    assert_eq!(
        cache
            .reap_retired(ReapBudget { blocks: 0, ..step })
            .expect("zero")
            .inspected,
        0
    );
    let claim = cache
        .reap_retired(step)
        .expect("claim")
        .work
        .expect("ready");
    assert_eq!(cache.reap_retired(step).expect("competing scan").busy, 1);
    drop(claim);
    A.verify(3);
    for left in [2, 1, 0] {
        let result = thread::spawn(move || {
            cache
                .reap_retired(step)
                .expect("scan")
                .work
                .expect("ticket")
                .finish()
        })
        .join()
        .expect("reaper");
        assert_eq!(result.blocks, 1);
        assert_eq!(result.complete, left == 0);
        assert_eq!(cache.snapshot().charged_bytes, Some(size * left));
        A.verify(left);
    }
    assert!(cache.reap_retired(step).expect("done").work.is_none());
    assert_ne!(
        first.tag,
        cache.try_register_current_thread().expect("reuse").tag
    );
    cache.retire_current_thread().expect("retire");
    assert_eq!(cache.snapshot().handoffs, 1);
}

#[cfg(feature = "managed-retire")]
#[test]
fn forgotten_claim_keeps_a_slot_without_authorizing_a_second_owner() {
    static A: Tracker = Tracker::new();
    static CELL: ThreadCacheStorage<Tracker, 1, 1> = ThreadCacheStorage::new();
    static REG: OwnerRegistry<Tracker, 1, 1, 1> = OwnerRegistry::new();
    let c = class(8, 8);
    let cache = CELL
        .try_init_in(
            &A,
            &REG,
            CacheConfig {
                classes: [c],
                budget: None,
                policy: CachePolicy::default().with_managed(true),
            },
        )
        .expect("cache");
    cache.try_register_current_thread().expect("register");
    cache.handoff_current_thread().expect("empty but exclusive");
    let step = ReapBudget {
        slots: 1,
        classes: 1,
        blocks: 1,
    };
    let work = cache.reap_retired(step).expect("scan").work.expect("claim");
    forget(work);
    assert_eq!(cache.reap_retired(step).expect("retry").busy, 1);
    assert_eq!(cache.try_register_current_thread(), Err(ContextError::Full));
    pair(cache, c.request());
    A.verify(0);
}

#[test]
fn upstream_reentry_cannot_retire_or_mutate_a_live_table() {
    struct Reenter;
    static A: Tracker = Tracker::new();
    static CELL: ThreadCacheStorage<Reenter, 1, 2> = ThreadCacheStorage::new();
    static REG: OwnerRegistry<Reenter, 1, 2, 1> = OwnerRegistry::new();
    static REJECTED: AtomicUsize = AtomicUsize::new(0);
    fn probe() {
        if let Some(cache) = CELL.get()
            && matches!(cache.try_register_current_thread(), Err(ContextError::Busy))
            && matches!(cache.retire_current_thread(), Err(ContextError::Busy))
            && matches!(cache.try_flush_current_thread(), Err(ContextError::Busy))
        {
            REJECTED.fetch_add(1, Ordering::Relaxed);
        }
    }
    // SAFETY: Probes do not change the domain or request.
    unsafe impl Allocate for Reenter {
        fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
            probe();
            A.try_allocate(goal)
        }
    }
    // SAFETY: The tracker remains the sole upstream and probes do not allocate.
    unsafe impl Release for Reenter {
        unsafe fn release(&self, p: LiveBlock) {
            probe();
            // SAFETY: Exact forwarding of the caller's unique ownership.
            unsafe { A.release(p) };
        }
    }
    let c = class(8, 8);
    let cache = CELL
        .try_init_in(
            &Reenter,
            &REG,
            CacheConfig {
                classes: [c],
                budget: None,
                policy: Default::default(),
            },
        )
        .expect("cache");
    cache.try_register_current_thread().expect("owner");
    #[cfg(feature = "managed-retire")]
    assert_eq!(cache.handoff_current_thread(), Err(ContextError::Disabled));
    pair(cache, c.request());
    assert_eq!(cache.flush_current_thread(), 1);
    pair(cache, c.request());
    cache.retire_current_thread().expect("detach");
    assert_eq!(REJECTED.load(Ordering::Relaxed), 4);
    A.verify(0);
}
