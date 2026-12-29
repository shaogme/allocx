//! Model the production endpoints, not a second allocator algorithm.
extern crate std;

use self::std::{
    alloc::{Layout, alloc, dealloc},
    ptr::NonNull,
};
use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, LiveBlock, Release, ResizeRange,
    validate_resize_ranges,
};
use loom::{
    model::Builder,
    sync::{Arc, Mutex, mpsc},
    thread,
};

use crate::{QuotaLimits, ShardedQuota, SnapshotError, Watermarks};

struct Slots;

struct SuspendRefusal {
    inner: Slots,
    entered: mpsc::Sender<()>,
    resume: Mutex<mpsc::Receiver<()>>,
}

struct Handoff(LiveBlock);

// SAFETY: Sole record in this model's globally allocated independent Slot,
// no aliases or initialized !Send values; moved by Loom join, never copied.
unsafe impl Send for Handoff {}

fn goal(r: usize, c: usize) -> AllocGoal {
    AllocRequest::try_new(Layout::from_size_align(r, 1).expect("layout"))
        .expect("nonzero")
        .with_ceiling(c)
        .expect("ceiling")
}

fn backing() -> Layout {
    Layout::new::<[u8; 32]>()
}

// SAFETY: Real independent fixed storage. The sentinel r=3 fails only before publication.
unsafe impl Allocate for Slots {
    fn try_allocate(&self, next: AllocGoal) -> Result<LiveBlock, AllocError> {
        thread::yield_now();
        if next.request().layout().size() == 3 {
            return Err(AllocError::would_block());
        }
        if next.request().layout().align() != 1 || next.request().layout().size() > 32 {
            return Err(AllocError::unsupported_layout());
        }
        let p = NonNull::new(unsafe { alloc(backing()) }).ok_or(AllocError::exhausted())?;
        Ok(unsafe { LiveBlock::issue(p, next, next.ceiling().min(32)) })
    }
}

// SAFETY: Each release consumes one block; renewal rejects nontrivial maps before commitment.
unsafe impl Release for Slots {
    unsafe fn release(&self, current: LiveBlock) {
        unsafe { dealloc(current.pointer().as_ptr(), backing()) };
        thread::yield_now();
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_resize_ranges(current, next, ranges)?;
        if !ranges.is_empty()
            || next.request().layout().align() != 1
            || next.request().layout().size() > 32
        {
            return Err(AllocError::unsupported_layout());
        }
        thread::yield_now();
        if next.request().layout().size() == 3 {
            return Err(AllocError::would_block());
        }
        *current = unsafe { LiveBlock::issue(current.pointer(), next, next.ceiling().min(32)) };
        Ok(())
    }
}

// SAFETY: A suspended attempt has not allocated or published anything.
unsafe impl Allocate for SuspendRefusal {
    fn try_allocate(&self, next: AllocGoal) -> Result<LiveBlock, AllocError> {
        if next.request().layout().size() == 3 {
            self.entered.send(()).expect("pending reached the backend");
            self.resume
                .lock()
                .expect("receiver")
                .recv()
                .expect("resume");
            return Err(AllocError::would_block());
        }
        self.inner.try_allocate(next)
    }
}

// SAFETY: The successful path delegates to the same stable Slots instance.
unsafe impl Release for SuspendRefusal {
    unsafe fn release(&self, current: LiveBlock) {
        unsafe { self.inner.release(current) }
    }
}

fn explore(preemptions: usize, run: impl Fn() + Send + Sync + 'static) {
    let mut model = Builder::new();
    model.max_threads = 2;
    model.preemption_bound = Some(preemptions);
    model.check(run);
}

#[test]
fn loom_impossible_minimum_cannot_take_the_only_block_from_a_fitting_peer() {
    explore(3, || {
        let q = Arc::new(
            ShardedQuota::<_, 2>::try_with_access_limit(
                Slots,
                QuotaLimits::new(100, 1),
                Watermarks::global(),
                8,
            )
            .expect("root"),
        );
        let peer = q.clone();
        let bad = thread::spawn(move || {
            assert_eq!(
                peer.lane(1)
                    .expect("lane")
                    .try_allocate(goal(16, 16))
                    .expect_err("E"),
                AllocError::quota_exceeded()
            );
        });
        let winner = q.try_allocate(goal(8, 16)).expect("uniquely fitting");
        assert_eq!(winner.granted_len(), 8);
        bad.join().expect("worker");
        unsafe {
            q.release(winner);
        }
    });
}

#[test]
fn loom_last_e_or_block_has_one_live_ticket_across_lanes() {
    for limits in [(QuotaLimits::new(3, 2), 1), (QuotaLimits::new(3, 1), 3)] {
        explore(2, move || {
            let q = Arc::new(
                ShardedQuota::<_, 2>::try_with_access_limit(
                    Slots,
                    limits.0,
                    Watermarks::global(),
                    limits.1,
                )
                .expect("root"),
            );
            let peer = q.clone();
            let other = thread::spawn(move || {
                peer.lane(1)
                    .expect("lane")
                    .try_allocate(goal(1, 3))
                    .ok()
                    .map(Handoff)
            });
            let one = q.try_allocate(goal(1, 3)).ok();
            let two = other.join().expect("join");
            assert_ne!(one.is_some(), two.is_some());
            let ticket = one
                .or_else(|| two.map(|handoff| handoff.0))
                .expect("one winner");
            let snap = q.try_access_snapshot().expect("settled");
            assert_eq!(snap.live_accessible_bytes(), limits.1);
            assert_eq!(snap.quota().live_blocks(), 1);
            unsafe {
                q.release(ticket);
            }
        });
    }
}

#[test]
fn loom_snapshot_rejects_staged_and_cancelled_credit_including_cache_transfers() {
    explore(2, || {
        let limits = QuotaLimits::new(8, 2);
        let (entered, observe) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let inner = SuspendRefusal {
            inner: Slots,
            entered,
            resume: Mutex::new(wait),
        };
        let q = Arc::new(
            ShardedQuota::<_, 2>::try_with_access_limit(
                inner,
                limits,
                Watermarks::new(QuotaLimits::new(1, 0), limits),
                8,
            )
            .expect("root"),
        );
        let peer = q.clone();
        let worker = thread::spawn(move || {
            assert_eq!(
                peer.lane(1)
                    .expect("lane")
                    .try_allocate(goal(3, 8))
                    .expect_err("precommit fault"),
                AllocError::would_block()
            );
        });
        observe
            .recv()
            .expect("the complete reservation is now pending");
        assert_eq!(q.try_access_snapshot(), Err(SnapshotError::Busy));
        resume.send(()).expect("allow cancellation");
        match q.try_access_snapshot() {
            Ok(s) => {
                assert_eq!(s.live_accessible_bytes(), 0);
                assert_eq!(s.quota().live_blocks(), 0);
            }
            Err(e) => assert_eq!(e, SnapshotError::Busy),
        }
        worker.join().expect("before reuse");
        let b = q
            .try_allocate(goal(8, 8))
            .expect("rollback and one pressure sweep");
        unsafe {
            q.lane(1).expect("opposite").release(b);
        }
        let snap = q.try_access_snapshot().expect("drained");
        assert_eq!(
            (
                snap.quota().live_requested_bytes(),
                snap.live_accessible_bytes()
            ),
            (0, 0)
        );
    });
}

#[test]
fn loom_opposite_resize_deltas_do_not_loan_old_access_to_a_competing_ticket() {
    explore(2, || {
        let q = Arc::new(
            ShardedQuota::<_, 2>::try_with_access_limit(
                Slots,
                QuotaLimits::new(8, 2),
                Watermarks::global(),
                4,
            )
            .expect("root"),
        );
        let (ready, go) = mpsc::channel();
        let peer = q.clone();
        let writer = thread::spawn(move || {
            let mut b = peer.try_allocate(goal(1, 4)).expect("old");
            ready.send(()).expect("ready");
            let e =
                unsafe { peer.try_resize(&mut b, goal(3, 3), &[]) }.expect_err("precommit refusal");
            assert_eq!(e, AllocError::would_block());
            assert_eq!(b.granted_len(), 4);
            Handoff(b)
        });
        go.recv().expect("old charged");
        assert_eq!(
            q.lane(1)
                .expect("peer")
                .try_allocate(goal(1, 1))
                .expect_err("no early refund"),
            AllocError::quota_exceeded()
        );
        let b = writer.join().expect("ticket").0;
        unsafe {
            q.release(b);
        }
        let b = q.try_allocate(goal(4, 4)).expect("drained budget");
        unsafe {
            q.release(b);
        }
    });
}

#[test]
fn loom_one_rollback_does_not_erase_same_lane_peer_or_its_next_generation() {
    explore(2, || {
        let limits = QuotaLimits::new(8, 2);
        let q = Arc::new(
            ShardedQuota::<_, 2>::try_with_access_limit(Slots, limits, Watermarks::global(), 8)
                .expect("root"),
        );
        let peer = q.clone();
        let cancel = thread::spawn(move || {
            assert_eq!(
                peer.try_allocate(goal(3, 4)).expect_err("backend refusal"),
                AllocError::would_block()
            );
        });
        let b = q.try_allocate(goal(1, 4)).expect("peer fits");
        unsafe {
            q.lane(1).expect("other lane").release(b);
        }
        let next = q
            .try_allocate(goal(1, 4))
            .expect("same logical balance, different ticket");
        cancel.join().expect("cancel");
        let s = q.try_access_snapshot().expect("settled");
        assert_eq!(
            [
                s.quota().live_requested_bytes(),
                s.quota().live_blocks(),
                s.live_accessible_bytes()
            ],
            [1, 1, 4]
        );
        unsafe {
            q.release(next);
        }
    });
}

#[test]
fn loom_poison_stops_admission_not_valid_retirement_or_its_refund() {
    use core::sync::atomic::Ordering::SeqCst;

    explore(2, || {
        let mut q = ShardedQuota::<_, 2>::try_with_access_limit(
            Slots,
            QuotaLimits::new(8, 1),
            Watermarks::global(),
            8,
        )
        .expect("root");
        let b = q.try_allocate(goal(2, 8)).expect("one live ticket");
        let ledger = &q.ledger;
        let e = &q.access[0];
        // Only the test injects an out-of-range balance. Speculative reads must
        // report, not spread, corruption; invalid admission then freezes credit.
        e.free.store(9, SeqCst);
        assert_eq!(q.try_access_snapshot(), Err(SnapshotError::Corrupt));
        assert!(ledger.check_admission().is_ok());
        assert_eq!(
            q.try_allocate(goal(1, 1)).expect_err("impossible balance"),
            AllocError::corrupt_state()
        );
        e.free.store(0, SeqCst);
        // SAFETY: The fault was in budget metadata; the backing and sole ticket are unchanged.
        unsafe { q.lane(1).expect("peer").release(b) };
        assert_eq!(e.free.load(SeqCst), 8);
        assert_eq!(q.access_snapshot_mut(), Err(SnapshotError::Corrupt));
        assert_eq!(
            q.try_allocate(goal(1, 1)).expect_err("no resurrection"),
            AllocError::corrupt_state()
        );
    });
}
