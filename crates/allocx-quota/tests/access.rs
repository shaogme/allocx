//! One allocation domain, two independent byte limits, no per-lane ownership.
#![cfg(all(
    feature = "sharded",
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]

use std::{
    alloc::{Layout, alloc, dealloc},
    cell::Cell,
    num::NonZeroUsize,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::{self, NonNull},
};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, InPlaceResize, LiveBlock, LiveSlot, Release,
    ResizeRange, validate_resize_ranges,
};
use allocx_quota::{QuotaInitReason, QuotaLimits, ShardedQuota, SnapshotError, Watermarks};

#[derive(Clone, Copy, Default)]
enum Fault {
    #[default]
    Never,
    Refuse,
    Unwind,
}

#[derive(Default)]
struct Issuer<'a> {
    next: Cell<Fault>,
    callback: Cell<Option<&'a dyn Fn()>>,
    calls: Cell<usize>,
    last: Cell<Option<AllocGoal>>,
    slot: Cell<*mut LiveSlot>,
    retired: Cell<Option<(AllocRequest, usize)>>,
}

struct ValueOnly<'a>(&'a Issuer<'a>);

struct Empty;

const ZERO: QuotaLimits = QuotaLimits::new(0, 0);

static STATIC: ShardedQuota<Empty, 2, 1> =
    match ShardedQuota::try_with_access_limit(Empty, ZERO, Watermarks::global(), usize::MAX) {
        Ok(root) => root,
        Err(_) => panic!("static quota configuration"),
    };

fn goal(bytes: usize, ceiling: usize) -> AllocGoal {
    AllocRequest::try_new(Layout::from_size_align(bytes, 1).expect("layout"))
        .expect("nonzero")
        .with_ceiling(ceiling)
        .expect("goal")
}

fn backing() -> Layout {
    Layout::from_size_align(64, 64).expect("fixed test backing")
}

fn error() -> AllocError {
    AllocError::would_block().with_prior(AllocError::metadata_exhausted())
}

fn unwind_before_commit() {
    panic!("precommit fault");
}

impl Issuer<'_> {
    fn actual(&self, next: AllocGoal) -> Result<usize, AllocError> {
        let layout = *next.request().layout();
        if layout.align() > 64 || layout.size() > 64 {
            Err(AllocError::unsupported_layout())
        } else {
            Ok(next.ceiling().min(32.max(layout.size())))
        }
    }

    fn before(&self, next: AllocGoal) -> Result<(), AllocError> {
        self.calls.set(self.calls.get() + 1);
        self.last.set(Some(next));
        let fault = self.next.take();
        if let Some(f) = self.callback.take() {
            f();
        }
        if matches!(fault, Fault::Unwind) {
            unwind_before_commit();
        }
        if matches!(fault, Fault::Refuse) {
            Err(error())
        } else {
            Ok(())
        }
    }

    fn acquire(&self) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: One independently owned aligned allocation, always retired with this layout.
        NonNull::new(unsafe { alloc(backing()) }).ok_or(AllocError::exhausted())
    }

    fn renew(&self, current: &mut LiveBlock, next: AllocGoal) -> Result<(), AllocError> {
        let actual = self.actual(next)?;
        self.before(next)?;
        // SAFETY: The original 64-byte slot covers the whole new prefix and alignment.
        *current = unsafe { LiveBlock::issue(current.pointer(), next, actual) };
        Ok(())
    }
}

// SAFETY: Separate 64-byte backing, never expose alignment, padding or a larger goal as authority.
unsafe impl Allocate for Issuer<'_> {
    fn try_allocate(&self, next: AllocGoal) -> Result<LiveBlock, AllocError> {
        let actual = self.actual(next)?;
        self.before(next)?;
        // SAFETY: One complete record is issued at the final commit.
        Ok(unsafe { LiveBlock::issue(self.acquire()?, next, actual) })
    }

    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        ceiling: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        // SAFETY: The incoming parts were validated before dispatch; stage only in a vacant slot.
        let next = unsafe { AllocGoal::from_slot_args(request, ceiling) };
        let actual = self.actual(next)?;
        self.slot.set(ptr::from_mut(slot));
        let staged = unsafe { slot.prepare(request, actual) };
        self.before(next)?;
        // SAFETY: No fallible step follows publication.
        unsafe { staged.publish(self.acquire()?) };
        Ok(())
    }
}

// SAFETY: Independently owned backing; reject non-identity mappings without changing the ticket.
unsafe impl Release for Issuer<'_> {
    unsafe fn release(&self, current: LiveBlock) {
        self.retired
            .set(Some((current.request(), current.granted_len())));
        // SAFETY: This is the caller's sole allocation from acquire.
        unsafe { dealloc(current.pointer().as_ptr(), backing()) };
    }

    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        self.slot.set(ptr::from_mut(slot));
        // SAFETY: The unique live slot is cleared exactly once, retaining the original record.
        unsafe { self.release(slot.take().unwrap_unchecked()) };
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_resize_ranges(current, next, ranges)?;
        if ranges
            .iter()
            .any(|r| r.source_offset != r.destination_offset)
        {
            return Err(AllocError::unsupported_layout());
        }
        self.renew(current, next)
    }
}

// SAFETY: The one backing allocation and its provenance never change.
unsafe impl InPlaceResize for Issuer<'_> {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
    ) -> Result<(), AllocError> {
        self.renew(current, next)
    }
}

// SAFETY: This deliberately retains Core's default slot adapters.
unsafe impl Allocate for ValueOnly<'_> {
    fn try_allocate(&self, next: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.0.try_allocate(next)
    }
}

// SAFETY: The underlying unmodified unique record is consumed exactly once.
unsafe impl Release for ValueOnly<'_> {
    unsafe fn release(&self, current: LiveBlock) {
        unsafe { self.0.release(current) }
    }
}

// SAFETY: Never issues a block.
unsafe impl Allocate for Empty {
    fn try_allocate(&self, _: AllocGoal) -> Result<LiveBlock, AllocError> {
        Err(AllocError::exhausted())
    }
}

// SAFETY: No valid live ticket exists from this endpoint.
unsafe impl Release for Empty {
    unsafe fn release(&self, _: LiveBlock) {}
}

fn check<const N: usize, const E: usize, A: Release>(
    q: &ShardedQuota<A, N, E>,
    expected: [usize; 3],
) {
    let sample = q.try_access_snapshot().expect("quiescent");
    let paired = sample.quota();
    assert_eq!(
        [
            paired.live_requested_bytes(),
            paired.live_blocks(),
            sample.live_accessible_bytes()
        ],
        expected
    );
    assert_eq!(sample.access_limit(), q.access_limit());
    assert_eq!(q.try_snapshot(), Ok(paired));
}

#[test]
fn construction_extremes_and_exact_domains() {
    assert_eq!(STATIC.access_limit(), Some(usize::MAX));
    let inner = Issuer::default();
    for (limits, reason) in [
        (
            QuotaLimits::new(usize::MAX, 1),
            QuotaInitReason::LimitsNotPackable,
        ),
        (ZERO, QuotaInitReason::InvalidWatermarks),
    ] {
        let e = ShardedQuota::<_, 1>::try_with_access_limit(
            &inner,
            limits,
            Watermarks::new(ZERO, QuotaLimits::new(1, 1)),
            usize::MAX,
        )
        .err()
        .expect("invalid");
        assert_eq!(reason, e.reason());
        assert!(ptr::eq(e.into_inner(), &inner));
    }
    let exact =
        ShardedQuota::<_, 2>::try_new(&inner, QuotaLimits::new(64, 2), Watermarks::global())
            .expect("exact");
    let owner = exact.try_allocate(goal(17, 52)).expect("ordinary");
    assert_eq!(owner.granted_len(), 17);
    assert_eq!(exact.access_limit(), None);
    check(&exact, [17, 1, 17]);
    // SAFETY: Move the one exact record to its original issuer.
    unsafe { exact.release(owner) };
    for max in [0, 16, 17, usize::MAX] {
        let mut q = ShardedQuota::<_, 1>::try_with_access_limit(
            &inner,
            QuotaLimits::new(64, 2),
            Watermarks::global(),
            max,
        )
        .expect("independent");
        let before = inner.calls.get();
        let owner = q.try_allocate(goal(17, isize::MAX as usize));
        if max < 17 {
            assert_eq!(
                owner.expect_err("no partial minimum"),
                AllocError::quota_exceeded()
            );
            assert_eq!(before, inner.calls.get());
        } else {
            let owner = owner.expect("fit");
            assert_eq!(owner.granted_len(), max.min(32));
            assert_eq!(
                q.access_snapshot_mut()
                    .expect("exclusive")
                    .live_accessible_bytes(),
                owner.granted_len()
            );
            unsafe { q.release(owner) };
        }
        check(&q, [0, 0, 0]);
    }
}

#[test]
fn admission_clips_ceiling_charges_actual_and_excludes_exact() {
    let inner = Issuer::default();
    let mut q = ShardedQuota::<_, 2>::try_with_access_limit(
        &inner,
        QuotaLimits::new(64, 3),
        Watermarks::global(),
        52,
    )
    .expect("quota");
    let a = q.try_allocate(goal(17, 52)).expect("first");
    let b = q
        .lane(1)
        .expect("lane")
        .try_allocate(goal(17, 52))
        .expect("clip");
    assert_eq!((a.granted_len(), b.granted_len()), (32, 20));
    assert_eq!(inner.last.get(), Some(goal(17, 20)));
    check(&q, [34, 2, 52]);
    let before = inner.calls.get();
    assert_eq!(
        q.try_allocate(goal(1, 1)).expect_err("E exhausted"),
        AllocError::quota_exceeded()
    );
    assert_eq!(before, inner.calls.get());
    q.reclaim_idle().expect("only idle Q");
    assert_eq!(
        q.access_snapshot_mut()
            .expect("exclusive")
            .live_accessible_bytes(),
        52
    );
    unsafe {
        q.release(a);
        q.release(b);
    }
    check(&q, [0, 0, 0]);
}

#[test]
fn one_slot_sees_one_inner_call_and_keeps_prepared_failure_vacant() {
    for fallback in [false, true] {
        let inner = Issuer::default();
        let adapter = ValueOnly(&inner);
        let endpoint: &dyn Release = if fallback { &adapter } else { &inner };
        let q = ShardedQuota::<_, 2>::try_with_access_limit(
            endpoint,
            QuotaLimits::new(24, 1),
            Watermarks::global(),
            25,
        )
        .expect("quota");
        let lane = q.lane(1).expect("lane");
        let via: &dyn Release = &lane;
        let mut slot = LiveSlot::new();
        for fault in [Fault::Refuse, Fault::Unwind] {
            inner.next.set(fault);
            let n = inner.calls.get();
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                slot.try_allocate_with(via, goal(17, 64))
            }));
            match fault {
                Fault::Unwind => assert!(outcome.is_err()),
                _ => assert_eq!(outcome.expect("normal refusal"), Err(error())),
            }
            assert_eq!(inner.calls.get(), n + 1);
            assert!(slot.is_empty());
            check(&q, [0, 0, 0]);
        }
        slot.try_allocate_with(via, goal(17, 64)).expect("retry");
        if !fallback {
            assert!(ptr::eq(inner.slot.get(), &slot));
        }
        check(&q, [17, 1, 25]);
        let n = inner.calls.get();
        assert_eq!(
            slot.try_allocate_with(&q, goal(1, 1)),
            Err(AllocError::corrupt_state())
        );
        assert_eq!(inner.calls.get(), n);
        let mut moved = slot;
        let outer: &dyn Release = &q;
        unsafe {
            outer.release_from(&mut moved);
        }
        if !fallback {
            assert!(ptr::eq(inner.slot.get(), &moved));
        }
        assert!(moved.is_empty());
        assert_eq!(inner.retired.get(), Some((goal(17, 25).request(), 25)));
        check(&q, [0, 0, 0]);
    }
}

#[test]
fn resize_four_directions_and_same_layout_renewal_are_transactional() {
    let inner = Issuer::default();
    let q = ShardedQuota::<_, 2>::try_with_access_limit(
        &inner,
        QuotaLimits::new(64, 2),
        Watermarks::global(),
        64,
    )
    .expect("quota");
    let lane = q.lane(1).expect("lane");
    for next in [
        goal(24, 32),
        goal(24, 24),
        goal(15, 31),
        goal(15, 20),
        goal(17, 29),
    ] {
        for inplace in [false, true] {
            let mut slot = LiveSlot::new();
            slot.try_allocate_with(&q, goal(17, 25)).expect("setup");
            let owner = slot.as_record_mut().expect("live");
            let old = owner.pointer();
            unsafe {
                old.write(91);
                old.add(24).write(92);
            }
            for fault in [Fault::Refuse, Fault::Unwind, Fault::Never] {
                inner.next.set(fault);
                let calls = inner.calls.get();
                // SAFETY: One exclusive live record, only initialized bytes within the old grant.
                let result = catch_unwind(AssertUnwindSafe(|| unsafe {
                    if inplace {
                        lane.try_resize_in_place(owner, next)
                    } else {
                        lane.try_resize(owner, next, &[])
                    }
                }));
                assert_eq!(calls + 1, inner.calls.get());
                match fault {
                    Fault::Never => {
                        result.expect("no unwind").expect("renew");
                    }
                    Fault::Refuse => assert_eq!(result.expect("no unwind"), Err(error())),
                    Fault::Unwind => assert!(result.is_err()),
                }
                if matches!(fault, Fault::Never) {
                    assert_eq!(owner.request(), next.request());
                    check(&q, [next.request().layout().size(), 1, next.ceiling()]);
                } else {
                    assert_eq!(owner.pointer(), old);
                    assert_eq!(owner.request(), goal(17, 25).request());
                    assert_eq!(owner.granted_len(), 25);
                    assert_eq!(unsafe { (old.read(), old.add(24).read()) }, (91, 92));
                    check(&q, [17, 1, 25]);
                }
            }
            unsafe {
                q.release_from(&mut slot);
            }
            check(&q, [0, 0, 0]);
        }
    }
}

#[test]
fn reentry_commits_an_independent_ticket_and_cannot_spend_old_credit() {
    for fault in [Fault::Refuse, Fault::Unwind] {
        let inner = Issuer::default();
        let q = ShardedQuota::<_, 2>::try_with_access_limit(
            &inner,
            QuotaLimits::new(96, 2),
            Watermarks::global(),
            64,
        )
        .expect("quota");
        let lane = q.lane(1).expect("lane");
        let mut owner = q.try_allocate(goal(17, 32)).expect("old");
        let old = owner.pointer();
        unsafe {
            old.add(31).write(71);
        }
        let nested = Cell::new(None);
        let callback = || {
            assert_eq!(q.try_access_snapshot(), Err(SnapshotError::Busy));
            assert_eq!(
                lane.try_allocate(goal(33, 33)).expect_err("old charge"),
                AllocError::quota_exceeded()
            );
            nested.set(Some(
                lane.try_allocate(goal(17, 64)).expect("unrelated charge"),
            ));
        };
        inner.next.set(fault);
        inner.callback.set(Some(&callback));
        let result = catch_unwind(AssertUnwindSafe(|| unsafe {
            q.try_resize(&mut owner, goal(24, 25), &[])
        }));
        if matches!(fault, Fault::Unwind) {
            assert!(result.is_err());
        } else {
            assert_eq!(result.expect("refused"), Err(error()));
        }
        assert_eq!(owner.pointer(), old);
        assert_eq!(owner.granted_len(), 32);
        assert_eq!(unsafe { old.add(31).read() }, 71);
        check(&q, [34, 2, 64]);
        unsafe {
            lane.release(owner);
            q.release(nested.take().expect("nested success"));
        }
        check(&q, [0, 0, 0]);
    }
}

#[cfg(not(miri))]
fn states<const N: usize>() {
    let inner = Issuer::default();
    for bytes in 0..=5 {
        for blocks in 0..=2 {
            let limit = QuotaLimits::new(bytes, blocks);
            let high = if blocks == 0 { 0 } else { bytes };
            for marks in [
                Watermarks::global(),
                Watermarks::new(
                    QuotaLimits::new(high / 2, blocks.min(high) / 2),
                    QuotaLimits::new(high, blocks.min(high)),
                ),
            ] {
                for e in 0..=7 {
                    let q = ShardedQuota::<_, N>::try_with_access_limit(&inner, limit, marks, e)
                        .expect("settings");
                    for i in 0..N {
                        let one = q.lane(i).expect("first handle");
                        for j in 0..N {
                            let two = q.lane(j).expect("second handle");
                            for request in 1..=4 {
                                for ceil in request..=5 {
                                    let current = one.try_allocate(goal(request, ceil));
                                    assert_eq!(
                                        current.is_ok(),
                                        request <= bytes && request <= e && blocks > 0
                                    );
                                    let Ok(mut current) = current else { continue };
                                    let mut size = request;
                                    let mut grant = ceil.min(e);
                                    let second = two.try_allocate(goal(1, 3));
                                    assert_eq!(
                                        second.is_ok(),
                                        blocks > 1 && size < bytes && grant < e
                                    );
                                    let n = usize::from(second.is_ok());
                                    let access = if n == 0 { 0 } else { 3.min(e - grant) };
                                    let second = second.ok();
                                    for next in
                                        [goal(1, 1), goal(2, 5), goal(4, 4), goal(4, 5), goal(2, 2)]
                                    {
                                        let minimum = next.request().layout().size();
                                        // Independent serial oracle subtracts the *other* live owner only.
                                        let expected =
                                            minimum <= bytes - n && minimum <= e - access;
                                        let changed =
                                            unsafe { two.try_resize(&mut current, next, &[]) };
                                        assert_eq!(changed.is_ok(), expected);
                                        if expected {
                                            size = minimum;
                                            grant = next.ceiling().min(e - access);
                                        }
                                        assert_eq!(current.request().layout().size(), size);
                                        assert_eq!(current.granted_len(), grant);
                                        check(&q, [size + n, 1 + n, grant + access]);
                                    }
                                    if let Some(second) = second {
                                        unsafe { one.release(second) };
                                    }
                                    unsafe {
                                        two.release(current);
                                    }
                                    check(&q, [0, 0, 0]);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
#[cfg(not(miri))]
fn small_quiescent_one_and_two_ticket_transitions_match_independent_totals() {
    states::<1>();
    states::<2>();
    states::<3>();
}

#[test]
fn another_thread_cannot_spend_a_pending_ceiling_but_does_not_wait_for_the_backend() {
    use std::{
        sync::{
            Mutex,
            mpsc::{Receiver, Sender, channel},
        },
        thread,
        time::Duration,
    };

    struct Pause {
        entered: Sender<()>,
        resume: Mutex<Receiver<()>>,
    }

    // SAFETY: The sentinel operation blocks and refuses before acquiring storage.
    unsafe impl Allocate for Pause {
        fn try_allocate(&self, next: AllocGoal) -> Result<LiveBlock, AllocError> {
            if next.request().layout().size() == 17 {
                self.entered.send(()).expect("notify");
                self.resume
                    .lock()
                    .expect("receiver")
                    .recv_timeout(Duration::from_secs(10))
                    .expect("quota must not hold a gate across the callback");
                return Err(error());
            }
            if next.request().layout().align() > 64 || next.request().layout().size() > 64 {
                return Err(AllocError::unsupported_layout());
            }
            // SAFETY: This Pause endpoint owns the entire independent 64-byte backing.
            let p = NonNull::new(unsafe { alloc(backing()) }).ok_or(AllocError::exhausted())?;
            Ok(unsafe { LiveBlock::issue(p, next, next.ceiling().min(64)) })
        }
    }

    // SAFETY: All successful records use the one fixed global backing layout.
    unsafe impl Release for Pause {
        unsafe fn release(&self, current: LiveBlock) {
            unsafe { dealloc(current.pointer().as_ptr(), backing()) };
        }
    }

    let (entered, wait) = channel();
    let (resume, go) = channel();
    let inner = Pause {
        entered,
        resume: Mutex::new(go),
    };
    let q = ShardedQuota::<_, 2>::try_with_access_limit(
        inner,
        QuotaLimits::new(96, 2),
        Watermarks::global(),
        64,
    )
    .expect("root");
    thread::scope(|s| {
        let peer = s.spawn(|| {
            q.lane(1)
                .expect("origin")
                .try_allocate(goal(17, 64))
                .expect_err("backend refused")
        });
        wait.recv_timeout(Duration::from_secs(10))
            .expect("pending in backend");
        assert_eq!(q.try_access_snapshot(), Err(SnapshotError::Busy));
        assert_eq!(
            q.try_allocate(goal(1, 1))
                .expect_err("whole ceiling is pending"),
            AllocError::quota_exceeded()
        );
        resume.send(()).expect("finish");
        assert_eq!(peer.join().expect("join"), error());
    });
    let ticket = q.try_allocate(goal(64, 64)).expect("all E refunded");
    check(&q, [64, 1, 64]);
    unsafe {
        q.release(ticket);
    }
    check(&q, [0, 0, 0]);
}
