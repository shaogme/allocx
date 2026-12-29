//! Real endpoint pairings: independent Q, O and cache retention ledgers.
#![cfg(all(
    feature = "shared-book",
    feature = "thread-cache",
    feature = "sharded-quota",
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    ptr::NonNull,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use allocx::{
    cache::{
        CacheBudget, CacheConfig, CachePolicy, OwnerRegistry, ThreadCacheClass,
        ThreadCacheInitError, ThreadCacheStorage,
    },
    core::{
        AllocError, AllocGoal, AllocRequest, Allocate, BudgetError, Endpoint, LiveBlock, Metadata,
        Release,
    },
    quota::{
        BudgetLimits, Overlap, Port, Quota, QuotaLimits, ShardedQuota, Shared, SharedBook,
        Watermarks,
    },
};

#[cfg(feature = "managed-retire")]
use allocx::cache::ReapBudget;

struct Heap;

struct Paused {
    entered: AtomicBool,
    resume: AtomicBool,
}

struct Transfer(LiveBlock);

type Meta = Port<'static, Metadata, 2, Shared>;
type BoundHeap = Overlap<Heap, Port<'static, Endpoint, 2, Shared>>;
type Storage = ThreadCacheStorage<BoundHeap, 1, 2, Meta>;
type Registry = OwnerRegistry<BoundHeap, 1, 2, 2, Meta>;

// SAFETY: The test transfers exclusive custody on a Sync host heap; no alias remains.
unsafe impl Send for Transfer {}

impl Transfer {
    fn finish(self, a: &impl Release, request: AllocRequest) {
        assert_eq!(self.0.request(), request);
        // SAFETY: Only the original endpoint and initialized byte travel with this owner.
        let byte = unsafe { self.0.pointer().read() };
        unsafe { a.release(self.0) };
        assert_eq!(byte, 45);
    }
}

// SAFETY: Exact nonzero allocations are paired with the host heap.
unsafe impl Allocate for Heap {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let r = goal.request();
        let pointer =
            NonNull::new(unsafe { System.alloc(*r.layout()) }).ok_or_else(AllocError::exhausted)?;
        {
            // SAFETY: The fresh disjoint allocation meets the exact layout.
            Ok(unsafe { LiveBlock::issue(pointer, goal, goal.request().layout().size()) })
        }
    }
}

// SAFETY: The same endpoint receives the exact original live owner.
unsafe impl Release for Heap {
    unsafe fn release(&self, current: LiveBlock) {
        let r = current.request();
        let p = current.pointer();

        unsafe { System.dealloc(p.as_ptr(), *r.layout()) };
    }
}

// SAFETY: The pause changes only release timing.
unsafe impl Allocate for Paused {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        Heap.try_allocate(goal)
    }
}

// SAFETY: Delay before the original, once-only release. No allocation while paused.
unsafe impl Release for Paused {
    unsafe fn release(&self, current: LiveBlock) {
        if !self.entered.swap(true, Ordering::AcqRel) {
            while !self.resume.load(Ordering::Acquire) {
                thread::yield_now();
            }
        }
        unsafe { Heap.release(current) };
    }
}

fn request(bytes: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(bytes, 8).expect("layout")).expect("nonzero")
}

#[test]
fn moving_release_keeps_both_overlapping_blocks_and_staging_until_acceptance() {
    let book = SharedBook::<2>::new(
        BudgetLimits::unlimited()
            .with_overlap(160, 2)
            .with_transient(96),
    );
    let pause = Paused {
        entered: AtomicBool::new(false),
        resume: AtomicBool::new(false),
    };
    let a = Overlap::new(&pause, book.bind::<Endpoint>().expect("first"));
    let other = Overlap::new(Heap, book.bind::<Endpoint>().expect("other"));
    let q =
        ShardedQuota::<_, 2>::try_new(a, QuotaLimits::new(96, 1), Watermarks::global()).expect("Q");
    let old = request(64);
    let new = request(96);
    let result = thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let lane = q.lane(0).expect("lane");
            let mut ptr = lane.try_allocate(old.exact()).expect("old");
            // SAFETY: Unique allocation, no initialized survivors.
            unsafe { lane.try_resize(&mut ptr, new.exact(), &[]) }.expect("move");
            unsafe { ptr.pointer().write(45) };
            Transfer(ptr)
        });
        while !pause.entered.load(Ordering::Acquire) {
            thread::yield_now();
        }
        let snapshot = book.snapshot();
        let denied = other.try_allocate(request(1).exact());
        pause.resume.store(true, Ordering::Release);
        assert_eq!(snapshot.overlap().held, 160);
        assert_eq!(snapshot.blocks().held, 2);
        assert_eq!(snapshot.transient().pending, 96);
        assert_eq!(
            denied.expect_err("operation must reject this request"),
            AllocError::quota_exceeded()
        );
        worker.join().expect("thread")
    });
    assert_eq!(q.try_snapshot().expect("Q").live_requested_bytes(), 96);
    assert_eq!(book.snapshot().overlap().held, 96);
    assert_eq!(book.snapshot().transient().pending, 0);
    result.finish(&q.lane(1).expect("other lane"), new);
    book.stop_admission();
    assert!(book.is_drained());
    assert_eq!(q.try_snapshot().expect("Q").live_blocks(), 0);
}

fn config() -> CacheConfig<1> {
    let class =
        ThreadCacheClass::try_new(Layout::from_size_align(64, 16).expect("layout")).expect("class");
    let bytes = class.storage_request().layout().size();
    CacheConfig {
        classes: [class],
        budget: Some(CacheBudget::new(bytes * 4, [bytes * 4], bytes, bytes * 3)),
        policy: CachePolicy::default().with_credit_batch(2),
    }
}

#[test]
fn cached_backings_and_idle_credits_do_not_alias_live_or_prefix_charges() {
    static BOOK: SharedBook<2> = SharedBook::new(BudgetLimits::unlimited());
    static UPSTREAM: OnceLock<BoundHeap> = OnceLock::new();
    static STORAGE: Storage = Storage::new();
    static REGISTRY: Registry = Registry::new();
    let fixed = Storage::metadata_bytes::<2>();
    let bytes = config().classes[0].storage_request().layout().size();
    let prefix = bytes - 64;
    assert_eq!(bytes, 96);
    let heap = UPSTREAM.get_or_init(|| Overlap::new(Heap, BOOK.bind::<Endpoint>().expect("O")));
    let cache = STORAGE
        .try_init_budgeted(
            heap,
            &REGISTRY,
            config(),
            BOOK.bind::<Metadata>().expect("M"),
        )
        .expect("cache");
    let q = Quota::new(cache, QuotaLimits::new(37, 1));
    let r = request(37);
    let check = |live, retained, credit| {
        let state = cache.snapshot();
        let book = BOOK.snapshot();
        assert_eq!(q.stats().live_requested_bytes(), live);
        let backing = if live == 0 && retained == 0 { 0 } else { bytes };
        assert_eq!(book.overlap().held, backing);
        assert_eq!(
            book.metadata().held,
            fixed + usize::from(backing != 0) * prefix
        );
        assert_eq!(state.retained_bytes, retained);
        assert_eq!(state.credit_bytes, credit);
        assert_eq!(state.charged_bytes, Some(retained + credit));
    };
    cache.try_register_current_thread().expect("registered");
    let x = q.try_allocate(r.exact()).expect("first");
    check(37, 0, 0);
    // SAFETY: Matching unique return; only its cache admission changes.
    unsafe { q.release(x) };
    check(0, bytes, bytes);
    let y = q.try_allocate(r.exact()).expect("hit");
    check(37, 0, 2 * bytes);
    // SAFETY: Return the reissued sole block.
    unsafe { q.release(y) };
    check(0, bytes, bytes);
    cache.try_flush_current_thread().expect("flush");
    check(0, 0, 0);
    let late = q.try_allocate(r.exact()).expect("old registration");
    let _ = cache.retire_current_thread().expect("retired");
    cache
        .try_register_current_thread()
        .expect("new registration");
    // SAFETY: Late return is still bound to the original cache and exact request.
    unsafe { q.release(late) };
    check(0, 0, 0);
    let _ = cache.retire_current_thread().expect("retired");
    // An unclassified request with exactly the backing layout is not a prefix.
    let raw = config().classes[0].storage_request();
    let plain = cache.try_allocate(raw.exact()).expect("bypass");
    assert_eq!(BOOK.snapshot().metadata().held, fixed);
    unsafe { cache.release(plain) };
    check(0, 0, 0);
}

#[test]
fn registration_preflight_and_partial_refill_are_failure_atomic() {
    type S = ThreadCacheStorage<Heap, 1, 2, Meta>;
    type R = OwnerRegistry<Heap, 1, 2, 2, Meta>;
    const FIXED: usize = S::metadata_bytes::<2>();
    static LOW: SharedBook<2> = SharedBook::new(BudgetLimits::unlimited().with_metadata(FIXED - 1));
    static BOOK: SharedBook<2> =
        SharedBook::new(BudgetLimits::unlimited().with_metadata(FIXED + 32));
    static STORAGE: S = S::new();
    static REGISTRY: R = R::new();
    let failed = STORAGE.try_init_budgeted(
        &Heap,
        &REGISTRY,
        config(),
        LOW.bind::<Metadata>().expect("M"),
    );
    assert!(matches!(
        failed,
        Err(ThreadCacheInitError::Metadata(BudgetError::Limit { .. }))
    ));
    assert!(STORAGE.get().is_none());
    assert_eq!(LOW.snapshot().metadata().charged, 0);
    let cache = STORAGE
        .try_init_budgeted(
            &Heap,
            &REGISTRY,
            config(),
            BOOK.bind::<Metadata>().expect("M"),
        )
        .expect("reused");
    cache.try_register_current_thread().expect("registered");
    assert_eq!(cache.prefill_current_thread(0, 2), Ok(1));
    assert_eq!(BOOK.snapshot().metadata().held, FIXED + 32);
    assert_eq!(cache.snapshot().charged_bytes, Some(96));
    assert_eq!(cache.try_flush_current_thread().expect("flush").bytes, 96);
    assert_eq!(BOOK.snapshot().metadata().held, FIXED);
    cache.retire_current_thread().expect("retire");
}

#[cfg(feature = "managed-retire")]
#[test]
fn managed_handoff_does_not_refund_the_prefix_before_actual_drain() {
    type S = ThreadCacheStorage<Heap, 1, 2, Meta>;
    static BOOK: SharedBook<2> = SharedBook::new(BudgetLimits::unlimited());
    static STORAGE: S = S::new();
    static REGISTRY: OwnerRegistry<Heap, 1, 2, 2, Meta> = OwnerRegistry::new();
    let mut options = config();
    options.policy = options.policy.with_managed(true);
    let cache = STORAGE
        .try_init_budgeted(
            &Heap,
            &REGISTRY,
            options,
            BOOK.bind::<Metadata>().expect("M"),
        )
        .expect("cache");
    cache.try_register_current_thread().expect("registered");
    cache.prefill_current_thread(0, 1).expect("prefill");
    cache.handoff_current_thread().expect("handoff");
    let amount = ReapBudget {
        classes: 1,
        blocks: 1,
        slots: 2,
    };
    let work = cache
        .reap_retired(amount)
        .expect("scan")
        .work
        .expect("claim");
    assert_eq!(
        BOOK.snapshot().metadata().held,
        S::metadata_bytes::<2>() + 32
    );
    assert_eq!(work.finish().bytes, 96);
    assert_eq!(BOOK.snapshot().metadata().held, S::metadata_bytes::<2>());
}
