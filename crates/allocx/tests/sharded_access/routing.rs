use allocx::{
    core::Release,
    quota::QuotaLimits,
    shard::{FixedHome, ProbePolicy, ShardedAllocator, Window},
};

use crate::fixture::{Fixture, Storage};

#[cfg(feature = "shard-owner-table")]
use {
    allocx::{core::AllocError, shard::Bucket},
    allocx_testkit::GrantRecorder,
};

#[cfg(all(feature = "shard-owner-table", feature = "sync"))]
use {
    allocx::{
        core::{AllocGoal, Allocate, LiveBlock},
        quota::SnapshotError,
        sync::SpinLock,
    },
    std::{
        sync::atomic::{AtomicBool, Ordering::SeqCst},
        thread,
        time::{Duration, Instant},
    },
};

#[cfg(feature = "sharded-pools")]
use {allocx::shard::FixedPools, core::mem::MaybeUninit};

#[test]
fn request_only_window_clamps_even_an_explicit_outer_quota() {
    let mut store = Storage::new();
    let base = store.base_addr();
    let buddy = store.buddy();
    // SAFETY: The sole backing is the immutable full-window slice. It does
    // not overlap the quota, directory or independently owned storage.
    let shards = unsafe {
        ShardedAllocator::try_windows(
            [&buddy],
            [Window::new(base, 65536)],
            FixedHome::default(),
            ProbePolicy::OnlyHome,
        )
    }
    .unwrap_or_else(|_| panic!("window"));
    let q = Fixture::root(&shards, QuotaLimits::new(40, 2), 55);
    let b = Fixture::issue(q.lane(1).expect("lane"), Fixture::goal(17, 55));
    assert_eq!(b.granted_len(), 17);
    Fixture::balances(&q, 17, 17, 1);
    let (_, record) = b.into_raw_parts();
    // SAFETY: Route by this current record on the complete same quota root.
    unsafe { q.release(record) };
    Fixture::balances(&q, 0, 0, 0);
    assert_eq!(buddy.live_blocks(), 0);
}

#[cfg(feature = "sharded-pools")]
#[test]
fn credit_lane_zero_does_not_override_the_actual_buddy_shard() {
    let mut storage = vec![MaybeUninit::uninit(); 3 * 65536];
    let shards = FixedPools::<2>::try_buddy(
        &mut storage,
        FixedHome::default(),
        ProbePolicy::ProbeExhausted { attempts: 2 },
    )
    .expect("two fixed pools");
    let full = Fixture::issue(&shards, Fixture::goal(65536, 65536));
    let q = Fixture::root(&shards, QuotaLimits::new(17, 1), 32);
    let b = Fixture::issue(
        q.lane(0).expect("quota lane = exhausted home"),
        Fixture::goal(17, 32),
    );
    assert_eq!(b.granted_len(), 32);
    let actual = shards.window(1).expect("alternate shard");
    let start = b.pointer().addr().get();
    assert!(actual.start() <= start && start + 32 <= actual.start() + actual.bytes());
    let (_, record) = b.into_raw_parts();
    // SAFETY: Credit lane 1 can retire any owner in the same quota root;
    // physical routing is proved separately by the complete inner grant.
    unsafe { q.lane(1).expect("return").release(record) };
    Fixture::balances(&q, 0, 0, 0);
    let whole_other = Fixture::issue(
        shards.lane(1).expect("shard lane"),
        Fixture::goal(65536, 65536),
    );
    assert_eq!(whole_other.pointer().addr().get(), actual.start());
    drop(whole_other);
    drop(full);
}

#[cfg(feature = "shard-owner-table")]
#[test]
fn full_dynamic_bucket_rolls_back_pending_e_and_preserves_the_original_generation() {
    let mut store = Storage::new();
    let buddy = store.buddy();
    let trace = GrantRecorder::<_, 3>::new(&buddy);
    let mut table = [Bucket::<1>::new()];
    // SAFETY: One immutable Buddy over private storage; the independent,
    // exclusively bound table owns all lookup evidence for this root.
    let shards = unsafe {
        ShardedAllocator::try_table(
            [&trace],
            &mut table,
            FixedHome::default(),
            ProbePolicy::OnlyHome,
        )
    }
    .unwrap_or_else(|_| panic!("one bucket"));
    let q = Fixture::root(&shards, QuotaLimits::new(64, 2), 64);
    let mut old = Fixture::issue(q.lane(1).expect("lane"), Fixture::goal(17, 32));
    let base = old.pointer();
    old.bytes_mut()[31].write(0x8d);
    assert_eq!(
        old.try_resize_prefix(Fixture::goal(35, 64), 32),
        Err(AllocError::metadata_exhausted())
    );
    assert_eq!(old.pointer(), base);
    assert_eq!(old.granted_len(), 32);
    // SAFETY: The directory refusal preserved the entire old record and its data.
    assert_eq!(unsafe { old.bytes_mut()[31].assume_init() }, 0x8d);
    Fixture::balances(&q, 17, 32, 1);
    assert!(trace.recognizes(base, Fixture::goal(17, 17).request(), 32));
    assert_eq!(trace.live(), 1);
    drop(old);
    let all = Fixture::issue(&q, Fixture::goal(64, 64));
    assert_eq!((trace.live(), trace.mismatches()), (1, 0));
    Fixture::balances(&q, 64, 64, 1);
    drop(all);
    Fixture::balances(&q, 0, 0, 0);
    assert_eq!((trace.live(), trace.mismatches()), (0, 0));
}

#[cfg(all(feature = "shard-owner-table", feature = "sync"))]
#[derive(Default)]
struct Delay {
    entered: AtomicBool,
    resume: AtomicBool,
    expired: AtomicBool,
}

#[cfg(all(feature = "shard-owner-table", feature = "sync"))]
struct AfterFree<'a, A> {
    inner: A,
    delay: &'a Delay,
}

#[cfg(all(feature = "shard-owner-table", feature = "sync"))]
impl Delay {
    // The deadline is a deadlock detector, never a reason to declare the
    // ordering successful. Only the explicit resume makes the test pass.
    fn once(&self) {
        if self.entered.swap(true, SeqCst) {
            return;
        }
        let begin = Instant::now();
        while !self.resume.load(SeqCst) {
            if begin.elapsed() > Duration::from_secs(10) {
                self.expired.store(true, SeqCst);
                return;
            }
            thread::yield_now();
        }
    }
}

#[cfg(all(feature = "shard-owner-table", feature = "sync"))]
// SAFETY: The wrapper transfers all goals to one immutable, shared endpoint.
unsafe impl<A: Release> Allocate for AfterFree<'_, A> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.inner.try_allocate(goal)
    }
}

#[cfg(all(feature = "shard-owner-table", feature = "sync"))]
// SAFETY: The old owner is first handed off in full; after that only non-owning
// synchronization is touched, never the old base, record or restored storage.
unsafe impl<A: Release> Release for AfterFree<'_, A> {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: Forward exactly the original complete record.
        unsafe { self.inner.release(current) };
        self.delay.once();
    }
}

#[cfg(all(feature = "shard-owner-table", feature = "sync"))]
#[test]
fn old_address_is_reregistered_while_previous_refund_still_owes_its_distinct_grant() {
    let delay = Delay::default();
    let mut store = Storage::new();
    let mut dir = [Bucket::<1>::new()];
    // SAFETY: The bucket and fixed backing are disjoint. The wait holds no
    // backend or directory lock and touches no retired storage.
    let shards = unsafe {
        ShardedAllocator::try_table(
            [AfterFree {
                inner: SpinLock::new(store.buddy()),
                delay: &delay,
            }],
            &mut dir,
            FixedHome::default(),
            ProbePolicy::OnlyHome,
        )
    }
    .unwrap_or_else(|_| panic!("directory"));
    let q = Fixture::root(shards, QuotaLimits::new(100, 3), 56);
    let old = Fixture::issue(q.lane(1).expect("origin"), Fixture::goal(17, 25));
    let old_base = old.pointer();
    let mut new = thread::scope(|s| {
        let free = s.spawn(move || drop(old));
        while !delay.entered.load(SeqCst) {
            thread::yield_now();
        }
        assert_eq!(q.try_access_snapshot(), Err(SnapshotError::Busy));
        let fresh = Fixture::issue(&q, Fixture::goal(18, 31));
        assert_eq!(fresh.pointer(), old_base);
        assert_eq!(fresh.granted_len(), 31);
        assert_eq!(
            q.try_allocate(Fixture::goal(1, 1))
                .expect_err("the old 25 still charged"),
            AllocError::quota_exceeded()
        );
        delay.resume.store(true, SeqCst);
        free.join().expect("first retirement");
        assert!(
            !delay.expired.load(SeqCst),
            "root held a gate across release"
        );
        fresh
    });
    Fixture::balances(&q, 18, 31, 1);
    new.bytes_mut()[30].write(99);
    // SAFETY: This check uses only the newly issued ticket and its own grant.
    assert_eq!(unsafe { new.bytes_mut()[30].assume_init() }, 99);
    drop(new);
    Fixture::balances(&q, 0, 0, 0);
    let full = Fixture::issue(&q, Fixture::goal(56, 56));
    assert_eq!(full.granted_len(), 56);
    drop(full);
    Fixture::balances(&q, 0, 0, 0);
}

#[cfg(feature = "shard-owner-table")]
#[test]
fn table_lookup_uses_the_recorded_shard_and_full_grant_when_home_is_full() {
    let mut a = Storage::new();
    let mut b = Storage::new();
    let first = GrantRecorder::<_, 2>::new(a.buddy());
    let second = GrantRecorder::<_, 2>::new(b.buddy());
    let mut dir = [Bucket::<2>::new()];
    // SAFETY: The two complete Buddy trees have disjoint fixed backing and
    // the directory lives in separate storage until every issued ticket retires.
    let shards = unsafe {
        ShardedAllocator::try_table(
            [&first, &second],
            &mut dir,
            FixedHome::default(),
            ProbePolicy::ProbeExhausted { attempts: 2 },
        )
    }
    .unwrap_or_else(|_| panic!("dynamic table"));
    let home = Fixture::issue(&shards, Fixture::goal(65536, 65536));
    let q = Fixture::root(&shards, QuotaLimits::new(32, 1), 29);
    let value = Fixture::issue(q.lane(0).expect("home credit lane"), Fixture::goal(17, 32));
    assert_eq!(value.granted_len(), 29);
    assert!(second.recognizes(value.pointer(), Fixture::goal(17, 32).request(), 29));
    assert_eq!((first.live(), second.live()), (1, 1));
    Fixture::balances(&q, 17, 29, 1);
    let (_, ticket) = value.into_raw_parts();
    // SAFETY: Different credit lane, same complete outer root. The table
    // must route the current 17/29 record back to the second Buddy.
    unsafe { q.lane(1).expect("refund lane").release(ticket) };
    assert_eq!((first.live(), second.live()), (1, 0));
    assert_eq!((first.mismatches(), second.mismatches()), (0, 0));
    Fixture::balances(&q, 0, 0, 0);
    drop(home);
    assert_eq!(first.live(), 0);
}
