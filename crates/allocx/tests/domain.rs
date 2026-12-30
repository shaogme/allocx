#![cfg(all(
    feature = "deque",
    feature = "quota-stats-lanes",
    feature = "route",
    feature = "blocking-mutex",
    feature = "thread-cache"
))]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    ptr::NonNull,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

use allocx::{
    cache::{Cache, CacheClass},
    core::{
        AllocError, AllocGoal, AllocRequest, Allocate, Domain, Inspect, InspectNodeIndex,
        InspectOutput, LiveBlock, MemoryStats, MemoryStatsParts, Release, Trim, prove_same_domain,
    },
    deque::{LinkedList, TransferError},
    quota::{Quota, QuotaLimits, ShardedQuota, Watermarks},
    route::{Fallback, FallbackPolicy},
    stats::{AtomicStats, PeakMode, Stats},
    sync::{AllocMutex, FairAllocMutex, SpinLock},
};
use allocx_testkit::InspectStatsExt;

#[cfg(not(miri))]
use allocx::cache::{CacheConfig, OwnerRegistry, ThreadCacheClass, ThreadCacheStorage};

struct Heap(AtomicUsize);

impl Heap {
    const fn new() -> Self {
        Self(AtomicUsize::new(0))
    }

    fn live(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

// SAFETY: Test storage uses System with nonzero layouts; live ranges are disjoint.
unsafe impl Allocate for Heap {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        // SAFETY: The request is a valid nonempty layout.
        let block = NonNull::new(unsafe { System.alloc(*request.layout()) })
            .ok_or_else(AllocError::exhausted)?;
        self.0.fetch_add(1, Ordering::Relaxed);
        {
            // SAFETY: The fresh disjoint allocation meets the exact layout.
            Ok(unsafe { LiveBlock::issue(block, goal, goal.request().layout().size()) })
        }
    }
}

// SAFETY: The original pointer and exact request are returned to System once.
unsafe impl Release for Heap {
    unsafe fn release(&self, current: LiveBlock) {
        let request = current.request();
        let pointer = current.pointer();

        // SAFETY: The caller guarantees unique ownership and an exact live request.
        unsafe { System.dealloc(pointer.as_ptr(), *request.layout()) };
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Inspect for Heap {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_blocks: Some(self.live()),
            ..MemoryStatsParts::default()
        });
        output.push_node("domain-test::Heap", None, parent, stats);
    }
}

#[test]
fn common_upstream_does_not_authorize_bypassing_a_policy_or_a_ledger() {
    let heap = Heap::new();
    let upper = Domain::new(&heap);
    let accounts = Stats::new(Quota::new(&heap, QuotaLimits::new(1024, 2)));
    let other = Stats::new(Quota::new(&heap, QuotaLimits::new(1024, 2)));
    let a = Domain::new(&accounts);
    let b = Domain::new(&other);
    let mut src = LinkedList::new_in(a.handle().tagged::<u8>());
    let mut dst = LinkedList::new_in(a.handle().tagged::<u16>());
    let mut foreign = LinkedList::new_in(b.handle().tagged::<u16>());
    assert!(src.try_push_back(1_usize).is_ok());
    assert!(dst.try_push_back(2).is_ok());
    assert!(foreign.try_push_back(3).is_ok());
    let stats = accounts.inspect_stats();
    let quota = accounts.inner().stats();
    assert_eq!(stats.live_blocks(), Some(2));
    assert_eq!(stats.live_requested_bytes(), Some(6 * size_of::<usize>()));
    assert_eq!(quota.live_blocks(), 2);
    assert_eq!(
        foreign.try_append(&mut src),
        Err(TransferError::DomainUnproven)
    );
    assert_eq!(foreign.front(), Some(&3));
    assert_eq!(src.front(), Some(&1));
    assert_eq!(other.inner().stats().live_blocks(), 1);
    assert_eq!(other.inspect_stats().live_blocks(), Some(1));
    assert!(
        prove_same_domain(&a.handle().tagged::<u8>(), &upper.handle().tagged::<u8>()).is_none()
    );
    let inner = Domain::new(accounts.inner());
    assert!(prove_same_domain(&a.handle(), &inner.handle()).is_none());
    dst.try_append(&mut src).expect("at full quota");
    assert_eq!(stats, accounts.inspect_stats());
    assert_eq!(quota, accounts.inner().stats());
    drop(src);
    drop(dst);
    assert_eq!(accounts.inspect_stats().live_blocks(), Some(0));
    assert_eq!(accounts.inner().stats().live_requested_bytes(), 0);
    assert_eq!(heap.live(), 1);
    drop(foreign);
    assert_eq!(heap.live(), 0);
}

#[test]
fn full_resize_uses_net_growth_and_one_logical_owner() {
    let heap = Heap::new();
    let pipeline = Stats::new(Quota::new(&heap, QuotaLimits::new(64, 1)));
    let root = Domain::new(&pipeline);
    let old = AllocRequest::try_new(Layout::new::<[u8; 32]>()).expect("old");
    let new = AllocRequest::try_new(Layout::new::<[u8; 64]>()).expect("new");
    let first = root.handle();
    let second = root.handle();
    let mut p = first.try_allocate(old.exact()).expect("one slot");
    // SAFETY: No initialized bytes. Both handles share the same complete endpoint.
    unsafe { second.try_resize(&mut p, new.exact(), &[]) }.expect("net growth fits");
    assert_eq!(first.inspect_stats().live_requested_bytes(), Some(64));
    assert_eq!(pipeline.inner().stats().live_requested_bytes(), 64);
    assert_eq!(pipeline.inner().stats().live_blocks(), 1);
    // SAFETY: The successful resize left exactly this one current allocation.
    unsafe { first.release(p) };
    assert_eq!(heap.live(), 0);
    assert_eq!(pipeline.inner().stats().live_blocks(), 0);
}

#[test]
fn fallback_headers_remain_owned_by_the_outer_route() {
    let heap = Heap::new();
    let closed = Quota::new(&heap, QuotaLimits::new(0, 0));
    let open = Quota::new(&heap, QuotaLimits::new(4096, 8));
    // SAFETY: Both routes use System for disjoint live upstream blocks, including headers.
    let route = unsafe {
        Fallback::new(
            &closed,
            &open,
            FallbackPolicy::new(false, false, true, false),
        )
    };
    // SAFETY: The same disjointness holds with the two routes interchanged.
    let different = unsafe { Fallback::new(&open, &closed, FallbackPolicy::default()) };
    let root = Domain::new(&route);
    let mut src = LinkedList::new_in(root.handle());
    let mut dst = LinkedList::new_in(root.handle());
    let other = Domain::new(&different);
    let mut foreign = LinkedList::new_in(other.handle());
    assert!(src.try_push_back(9_usize).is_ok());
    assert_eq!(
        foreign.try_append(&mut src),
        Err(TransferError::DomainUnproven)
    );
    let before = open.stats();
    assert!(before.live_requested_bytes() > 3 * size_of::<usize>());
    dst.try_splice(0, &mut src).expect("same route");
    assert_eq!(open.stats(), before);
    assert_eq!(route.diagnostics().secondary_recoveries(), 1);
    assert_eq!(dst.pop_back(), Some(9));
    assert_eq!(open.stats().live_blocks(), 0);
    assert_eq!(heap.live(), 0);
}

#[test]
fn separate_accounting_lanes_require_a_shared_outer_anchor() {
    let heap = Heap::new();
    let quota =
        ShardedQuota::<_, 2>::try_new(&heap, QuotaLimits::new(1024, 8), Watermarks::global())
            .expect("quota");
    let stats = AtomicStats::<_, 2>::try_new(quota, PeakMode::Exact).expect("stats");
    let first = Domain::new(stats.quota_lane(0).expect("first"));
    let second = Domain::new(stats.quota_lane(1).expect("second"));
    let mut src = LinkedList::new_in(first.handle());
    let mut dst = LinkedList::new_in(second.handle());
    assert!(src.try_push_back(5).is_ok());
    assert_eq!(dst.try_append(&mut src), Err(TransferError::DomainUnproven));
    let mut local = LinkedList::new_in(first.handle());
    local.try_append(&mut src).expect("single lane");
    assert_eq!(
        stats.try_snapshot().expect("idle").stats().live_blocks(),
        Some(1)
    );
    drop(local);
    assert_eq!(
        stats.try_snapshot().expect("idle").stats().live_blocks(),
        Some(0)
    );
}

fn cache(heap: &Heap) -> Stats<Quota<Cache<&Heap, 1, 4>>> {
    let class =
        CacheClass::try_new(Layout::from_size_align(64, 16).expect("layout")).expect("class");
    let cache = Cache::try_new_in(heap, [class]).unwrap_or_else(|_| panic!("cache"));
    Stats::new(Quota::new(cache, QuotaLimits::new(128, 4)))
}

fn handoff<A: Release + Inspect + Sync + Trim>(heap: &Heap, lock: &mut A) {
    {
        let root = Domain::new(&*lock);
        let mut src = LinkedList::new_in(root.handle());
        let mut dst = LinkedList::new_in(root.handle());
        assert!(src.try_push_back(7_usize).is_ok());
        assert!(dst.try_push_back(8_usize).is_ok());
        dst.try_splice(0, &mut src).expect("same lock");
        drop(src);
        thread::scope(|scope| {
            scope.spawn(move || {
                assert_eq!(dst.pop_front(), Some(7));
                drop(dst);
            });
        });
        let mut nodes = [None; 5];
        let mut counters = [];
        let mut out = InspectOutput::new(&mut nodes, &mut counters).expect("inspection");
        out.capture(&root.handle());
        assert_eq!(
            out.nodes()[1].expect("stats").stats().live_blocks(),
            Some(0)
        );
        assert_eq!(
            out.nodes()[2].expect("quota").stats().live_blocks(),
            Some(0)
        );
        assert_eq!(
            out.nodes()[3].expect("cache").stats().retained_bytes(),
            Some(128)
        );
        assert_eq!(heap.live(), 2);
    }
    assert_eq!(
        lock.try_trim(128).expect("drain cache").blocks_released(),
        2
    );
    assert_eq!(heap.live(), 0);
}

#[test]
fn allocation_only_locks_preserve_accounting_and_cache_release_across_threads() {
    let heap = Heap::new();
    handoff(&heap, &mut AllocMutex::new(cache(&heap)));
    handoff(&heap, &mut FairAllocMutex::new(cache(&heap)));
    handoff(&heap, &mut SpinLock::new(cache(&heap)));
}

#[cfg(not(miri))]
#[test]
fn foreign_release_of_a_transferred_node_bypasses_both_registered_contexts() {
    static UPSTREAM: Heap = Heap::new();
    static OWNERS: OwnerRegistry<Heap, 1, 4, 2> = OwnerRegistry::new();
    static STORAGE: ThreadCacheStorage<Heap, 1, 4> = ThreadCacheStorage::new();
    let class =
        ThreadCacheClass::try_new(Layout::from_size_align(64, 16).expect("layout")).expect("class");
    let cache = STORAGE
        .try_init_in(
            &UPSTREAM,
            &OWNERS,
            CacheConfig {
                classes: [class],
                budget: None,
                policy: Default::default(),
            },
        )
        .expect("init");
    thread::spawn(move || {
        cache
            .try_register_current_thread()
            .expect("first registration");
        let root = Domain::new(cache);
        let mut src = LinkedList::new_in(root.handle());
        let mut dst = LinkedList::new_in(root.handle());
        assert!(src.try_push_back(42_usize).is_ok());
        dst.try_append(&mut src).expect("append");
        drop(src);
        thread::scope(|scope| {
            scope.spawn(move || {
                cache.try_register_current_thread().expect("peer");
                drop(dst);
                assert_eq!(cache.flush_current_thread(), 0);
            });
        });
        assert_eq!(cache.flush_current_thread(), 0);
        assert_eq!(cache.snapshot().foreign_returns, 1);
        assert_eq!(UPSTREAM.live(), 0);
    })
    .join()
    .expect("owner exit");
    assert_eq!(UPSTREAM.live(), 0);
}
