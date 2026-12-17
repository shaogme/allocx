use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::{sync::mpsc::sync_channel, thread};

use allocx::{
    buddy::{Buddy, Inline64K},
    buffer::BufferSource,
    core::{AllocError, AllocGoal, Allocate, LiveBlock, Release},
    quota::{QuotaLimits, ShardedQuota},
    sync::SpinLock,
};

use crate::fixture::{Fixture, Storage};

#[cfg(feature = "quota-stats-lanes")]
use allocx::{
    core::LiveSlot,
    stats::{AtomicStats, PeakMode},
};

#[derive(Default)]
struct Received {
    calls: AtomicUsize,
    requests: AtomicUsize,
    grants: AtomicUsize,
    mismatches: AtomicUsize,
}

struct LoggedBuddy<'a> {
    inner: SpinLock<Buddy<BufferSource<'a>, Inline64K>>,
    tally: &'a Received,
}

type Domain<'a> = ShardedQuota<LoggedBuddy<'a>, 2, 1>;

/// This carrier can only originate at the fixed, shared Buddy root below and
/// can only retire to that same borrowed root. The only initialized value is u8.
struct RawByte<'q, 'm> {
    root: &'q Domain<'m>,
    ticket: LiveBlock,
}

// SAFETY: The owning test hands off one non-Copy ticket through a scoped join;
// RawByte is not Sync. No other reference to the payload outlives publication.
unsafe impl Send for RawByte<'_, '_> {}

// SAFETY: Forward the entire goal to this single locked Buddy.
unsafe impl Allocate for LoggedBuddy<'_> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.inner.try_allocate(goal)
    }
}

// SAFETY: The counters see only the original complete generation; the locked
// endpoint receives the ticket once. No pointer or owning alias is recorded.
unsafe impl Release for LoggedBuddy<'_> {
    unsafe fn release(&self, block: LiveBlock) {
        let request = block.request();
        let grant = block.granted_len();
        // SAFETY: The caller transfers this domain's current ticket.
        unsafe { self.inner.release(block) };
        self.tally
            .requests
            .fetch_add(request.layout().size(), SeqCst);
        self.tally.grants.fetch_add(grant, SeqCst);
        if request.layout().size() != 17 || request.layout().align() != 8 || grant != 32 {
            self.tally.mismatches.fetch_add(1, SeqCst);
        }
        self.tally.calls.fetch_add(1, SeqCst);
    }
}

impl<'q, 'm> RawByte<'q, 'm> {
    fn new(q: &'q Domain<'m>, lane: usize, marker: u8) -> Self {
        let ticket = q
            .lane(lane)
            .expect("sender")
            .try_allocate(Fixture::goal(17, 32))
            .expect("ticket");
        assert_eq!(ticket.granted_len(), 32);
        // SAFETY: This unique use initializes a single Send value in the grant tail.
        unsafe { ticket.pointer().as_ptr().add(31).write(marker) };
        Self { root: q, ticket }
    }

    fn finish(self, lane: Option<usize>) -> u8 {
        let Self { root, ticket } = self;
        let receiver = lane.map(|i| root.lane(i).expect("receiver"));
        let endpoint: &dyn Release = match &receiver {
            Some(lane) => lane,
            None => root,
        };
        assert_eq!(ticket.request(), Fixture::goal(17, 17).request());
        // SAFETY: The scoped transfer synchronized the u8 and no view survives.
        let byte = unsafe { ticket.pointer().as_ptr().add(31).read() };
        // SAFETY: A different lane is only another handle to the same recorded root.
        unsafe { endpoint.release(ticket) };
        byte
    }
}

#[test]
fn raw_tickets_and_owned_blocks_cross_threads_in_both_directions_even_on_one_lane() {
    let mut store = Storage::new();
    let tally = Received::default();
    let q = Fixture::root(
        LoggedBuddy {
            inner: SpinLock::new(store.buddy()),
            tally: &tally,
        },
        QuotaLimits::new(17, 1),
        32,
    );
    let mut previous = None;
    let choices = [(1, Some(0)), (0, Some(1)), (1, None), (1, Some(1))];
    for (from, to) in choices {
        let raw = thread::scope(|scope| {
            scope
                .spawn(|| RawByte::new(&q, from, 0xa5))
                .join()
                .expect("producer exited")
        });
        let current = raw.ticket.pointer();
        if let Some(old) = previous {
            // Only compare bases after quiescence; an old generation is never accessed.
            assert_eq!(old, current);
        }
        previous = Some(current);
        Fixture::balances(&q, 17, 32, 1);
        let seen = thread::scope(|scope| {
            scope
                .spawn(move || raw.finish(to))
                .join()
                .expect("raw consumer")
        });
        assert_eq!(seen, 0xa5);
        Fixture::balances(&q, 0, 0, 0);

        let qref = &q;
        let read = thread::scope(|scope| {
            let owner = scope
                .spawn(move || {
                    let mut b = Fixture::issue(
                        qref.lane(from).expect("producer lane"),
                        Fixture::goal(17, 32),
                    );
                    b.bytes_mut()[31].write(0x9c);
                    b
                })
                .join()
                .expect("OwnedBlock is Send as a whole");
            Fixture::balances(qref, 17, 32, 1);
            scope
                .spawn(move || {
                    let mut b = owner;
                    // SAFETY: Producer initialized the final granted byte.
                    let seen = unsafe { b.bytes_mut()[31].assume_init() };
                    let (_, ticket) = b.into_raw_parts();
                    let peer = to.map(|i| qref.lane(i).expect("target lane"));
                    let target: &dyn Release = match &peer {
                        Some(lane) => lane,
                        None => qref,
                    };
                    // SAFETY: The owning handle and target both belong to qref.
                    unsafe { target.release(ticket) };
                    seen
                })
                .join()
                .expect("owned consumer")
        });
        assert_eq!(read, 0x9c);
        Fixture::balances(&q, 0, 0, 0);
    }
    let count = choices.len() * 2;
    assert_eq!(tally.calls.load(SeqCst), count);
    assert_eq!(tally.requests.load(SeqCst), 17 * count);
    assert_eq!(tally.grants.load(SeqCst), 32 * count);
    assert_eq!(tally.mismatches.load(SeqCst), 0);
    let full = Fixture::issue(&q, Fixture::goal(17, 32));
    Fixture::balances(&q, 17, 32, 1);
    drop(full);
    Fixture::balances(&q, 0, 0, 0);
    assert_eq!(tally.calls.load(SeqCst), count + 1);
}

#[cfg(feature = "quota-stats-lanes")]
#[test]
fn linked_stats_lanes_report_their_own_grants_and_do_not_count_another_cut() {
    let mut store = Storage::new();
    let buddy = store.buddy();
    let inner = Fixture::root(&buddy, QuotaLimits::new(80, 3), 64);
    let outside = Fixture::issue(&inner, Fixture::goal(17, 23));
    {
        let nested = Fixture::root(&inner, QuotaLimits::new(50, 2), 52);
        let combined = AtomicStats::<_, 2>::try_new(nested, PeakMode::Exact).expect("stats");
        let out = combined.quota_lane(1).expect("paired");
        let back = combined.quota_lane(0).expect("other pair");
        let endpoint: &dyn Release = &out;
        let mut slot = LiveSlot::new();
        slot.try_allocate_with(endpoint, Fixture::goal(17, 52))
            .expect("32 actual");
        Fixture::balances(&inner, 34, 55, 2);
        let snapshot = combined.try_snapshot().expect("quiet");
        assert_eq!(snapshot.stats().live_requested_bytes(), Some(17));
        assert_eq!(snapshot.access_snapshot().live_bytes, Some(32));
        assert_eq!(snapshot.stats().live_blocks(), Some(1));
        assert_eq!(snapshot.access_snapshot().slack_bytes, Some(15));
        assert_eq!(
            out.try_allocate(Fixture::goal(10, 10))
                .expect_err("inner E only has 9"),
            AllocError::quota_exceeded()
        );
        // SAFETY: The other lane belongs to the same Stats+quota root. Only the current grant is retired.
        unsafe { back.release_from(&mut slot) };
        assert!(slot.is_empty());
        let snapshot = combined.try_snapshot().expect("quiet");
        assert_eq!(snapshot.stats().live_blocks(), Some(0));
        assert_eq!(snapshot.access_snapshot().live_bytes, Some(0));
        Fixture::balances(&inner, 17, 23, 1);
    }
    drop(outside);
    Fixture::balances(&inner, 0, 0, 0);
}

#[test]
fn simultaneous_workers_exchange_whole_owners_on_same_and_distinct_credit_lanes() {
    let mut store = Storage::new();
    let q = Fixture::root(SpinLock::new(store.buddy()), QuotaLimits::new(64, 3), 52);
    for lanes in [[1, 1], [1, 0]] {
        let (left, read_left) = sync_channel(1);
        let (right, read_right) = sync_channel(1);
        let domain = &q;
        thread::scope(|s| {
            for (id, (tx, rx)) in [(0, (left, read_right)), (1, (right, read_left))] {
                s.spawn(move || {
                    let mut mine = Fixture::issue(
                        domain.lane(lanes[id]).expect("issue lane"),
                        Fixture::goal(17, 26),
                    );
                    assert_eq!(mine.granted_len(), 26);
                    mine.bytes_mut()[25].write(0xb0 + id as u8);
                    assert!(tx.send(mine).is_ok());
                    let mut theirs = rx.recv().expect("peer sent one owner");
                    // SAFETY: The other worker wrote this tail byte before channel publication.
                    assert_eq!(
                        unsafe { theirs.bytes_mut()[25].assume_init() },
                        0xb0 + (1 - id) as u8
                    );
                    let (_, current) = theirs.into_raw_parts();
                    // SAFETY: Each worker holds only the other worker's synchronized ticket;
                    // both scopes retain the same root and neither reuses the old views.
                    unsafe {
                        domain
                            .lane(lanes[id])
                            .expect("receive lane")
                            .release(current)
                    };
                });
            }
        });
        Fixture::balances(&q, 0, 0, 0);
    }
}
