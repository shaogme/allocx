use allocx_bench::HostSystem;
use allocx_core::Release;
use allocx_quota::{Quota, QuotaLimits};
use allocx_rangemap::{EditCause, RangeMap, RangeSet};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};
use rangemap::RangeMap as Upstream;
use std::{
    cell::Cell,
    cmp::Ordering,
    num::NonZeroUsize,
    ops::Range,
    panic::{AssertUnwindSafe, catch_unwind},
    thread::Builder,
};

fn domain() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 24 * 1024,
        max_alignment: 128,
        max_metadata_records: 80,
    })
    .expect("model")
}

type Row = (Range<i32>, u32);

fn rows<A: Release>(m: &RangeMap<i32, u32, A>) -> Vec<Row> {
    m.segments()
        .map(|s| (*s.start..*s.end_exclusive, *s.value))
        .collect()
}

fn compressed(points: &[Option<u32>]) -> Vec<Row> {
    let mut r = Vec::new();
    let mut i = 0;
    while i < points.len() {
        let begin = i;
        let v = points[i];
        while i < points.len() && points[i] == v {
            i += 1;
        }
        if let Some(v) = v {
            r.push((begin as i32..i as i32, v));
        }
    }
    r
}

#[test]
fn exhaustive_and_random_traces_match_grid_and_upstream() {
    let a = domain();
    let mut m = RangeMap::new_in(&a);
    let mut set = RangeSet::new_in(&a);
    let mut u = Upstream::new();
    let n = if cfg!(miri) { 7 } else { 33 };
    let mut points = vec![None; n];
    let mut rand = 19_u32;
    for step in 0..if cfg!(miri) { 26 } else { 1200 } {
        rand = rand.wrapping_mul(1664525).wrapping_add(1013904223);
        let x = rand as usize % n;
        let y = rand.rotate_left(13) as usize % n;
        let r = x.min(y)..1 + x.max(y);
        let b = r.start as i32..r.end as i32;
        if step % 4 == 1 {
            m.try_erase(b.clone()).expect("erase");
            u.remove(b.clone());
            set.try_uncover(b).expect("set");
            points[r].fill(None);
        } else {
            let v = rand % 4;
            m.try_assign(b.clone(), v).expect("assign");
            u.insert(b.clone(), v);
            set.try_cover(b).expect("set");
            points[r].fill(Some(v));
        }
        let expected = compressed(&points);
        assert_eq!(rows(&m), expected);
        assert!(
            u.iter()
                .map(|(r, &v)| (r.clone(), v))
                .eq(expected.iter().cloned())
        );
        for (p, &v) in points.iter().enumerate() {
            assert_eq!(m.value_at(&(p as i32)).copied(), v);
            assert_eq!(set.contains_point(&(p as i32)), v.is_some());
        }
        let decomp = compressed(&points.iter().map(|v| v.map(|_| 0)).collect::<Vec<_>>());
        assert!(
            set.ranges()
                .map(|r| *r.start..*r.end)
                .eq(decomp.into_iter().map(|(r, _)| r))
        );
        let windows = if step % 40 == 0 && !cfg!(miri) {
            n as i32
        } else {
            3
        };
        for lo in 0..windows {
            for hi in lo..=windows {
                let got: Vec<_> = m
                    .overlapping(&lo..&hi)
                    .expect("window")
                    .map(|s| (*s.start..*s.end_exclusive, *s.value))
                    .collect();
                assert!(
                    got.iter().eq(expected
                        .iter()
                        .filter(|(r, _)| lo < hi && r.start < hi && lo < r.end))
                );
                assert_eq!(m.intersects(&lo..&hi), Ok(!got.is_empty()));
                let gap_points: Vec<_> = points[lo as usize..hi as usize]
                    .iter()
                    .map(|v| if v.is_none() { Some(0) } else { None })
                    .collect();
                let gap_ranges = compressed(&gap_points)
                    .into_iter()
                    .map(|(r, _)| lo + r.start..lo + r.end);
                assert!(
                    m.gaps_within(&lo..&hi)
                        .expect("gaps")
                        .map(|r| *r.start..*r.end)
                        .eq(gap_ranges)
                );
            }
        }
    }
}

#[test]
fn endpoints_and_borrowed_strings() {
    let a = domain();
    let mut m = RangeMap::new_in(&a);
    assert!(m.gaps_within(&4..&3).is_err());
    assert_eq!(m.gaps_within(&4..&4).expect("empty").count(), 0);
    for r in [4..4, Range { start: 4, end: 2 }] {
        let error = m.try_assign(r.clone(), 5).expect_err("invalid");
        assert_eq!(error.cause(), EditCause::InvalidBounds);
        assert_eq!(error.into_input(), (r, 5));
    }
    m.try_assign(i32::MAX - 1..i32::MAX, 9).expect("max");
    assert_eq!(m.value_at(&i32::MAX), None);
    let mut s = RangeMap::new_in(&a);
    s.try_assign("az".."zz", 1).expect("str");
    s.try_assign("go".."sun", 2).expect("split");
    assert!(
        s.overlapping(&"gnu"..&"hi")
            .expect("query")
            .map(|x| (*x.start, *x.value))
            .eq([("az", 1), ("go", 2)])
    );
    struct NotClone;

    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    struct NonCloneKey;
    let readonly = RangeMap::<NonCloneKey, NotClone, _>::new_in(&a);
    assert!(readonly.value_at(&NonCloneKey).is_none());
}

#[derive(Debug)]
struct Id {
    key: u32,
    id: u32,
}

impl Clone for Id {
    fn clone(&self) -> Self {
        Self {
            key: self.key,
            id: 0,
        }
    }
}

impl PartialEq for Id {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl Eq for Id {}

impl Ord for Id {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key.cmp(&other.key)
    }
}

impl PartialOrd for Id {
    fn partial_cmp(&self, b: &Self) -> Option<Ordering> {
        Some(self.cmp(b))
    }
}

fn id(key: u32, id: u32) -> Id {
    Id { key, id }
}

#[test]
fn failure_returns_exact_owned_inputs_and_preserves_domain() {
    // Filling exactly one leaf makes an internal cut of the first segment
    // require a split and root creation. Inject every actual preallocation.
    for offset in 1..=8 {
        let a = domain();
        let fault = FaultInjectingAllocator::new(&a, NonZeroUsize::new(1 + offset));
        let mut m = RangeMap::new_in(&fault);
        for i in 0..64 {
            m.try_assign(id(i * 4, 11)..id(i * 4 + 3, 12), id(4, 13))
                .expect("fill one leaf");
        }
        assert_eq!(fault.requests_seen(), 1);
        let before = a.inspect_stats().live_blocks();
        let result = m.try_assign(id(1, 26)..id(2, 27), id(5, 28));
        if fault.requests_seen() < 1 + offset {
            result.expect("all allocation steps permitted");
            assert_eq!(offset, fault.requests_seen());
            assert!(offset > 2);
            assert_eq!(m.segment_count(), 66);
            drop(m);
            assert_eq!(a.inspect_stats().live_blocks(), Some(0));
            return;
        }
        let e = result.expect_err("injected reservation failure");
        assert!(matches!(e.cause(), EditCause::Reserve(_)));
        let (r, v) = e.into_input();
        assert_eq!([r.start.id, r.end.id, v.id], [26, 27, 28]);
        assert!(m.segments().enumerate().all(|(i, seg)| {
            seg.start.key == i as u32 * 4
                && seg.end_exclusive.key == i as u32 * 4 + 3
                && [seg.start.id, seg.end_exclusive.id, seg.value.id] == [11, 12, 13]
        }));
        assert_eq!(m.segment_count(), 64);
        assert_eq!(a.inspect_stats().live_blocks(), before);
        drop(m);
        assert_eq!(a.inspect_stats().live_blocks(), Some(0));
    }
    panic!("bounded two-leaf/root reservation must eventually succeed");
}

#[derive(Debug)]
struct Trigger<'a> {
    v: u32,
    calls: &'a Cell<usize>,
    fail: &'a Cell<usize>,
}

impl Trigger<'_> {
    fn tick(&self) {
        let count = self.calls.get() + 1;
        self.calls.set(count);
        assert_ne!(count, self.fail.get(), "injected user callback");
    }
}

impl Clone for Trigger<'_> {
    fn clone(&self) -> Self {
        self.tick();
        Self {
            v: self.v,
            calls: self.calls,
            fail: self.fail,
        }
    }
}

impl PartialEq for Trigger<'_> {
    fn eq(&self, b: &Self) -> bool {
        self.tick();
        self.v == b.v
    }
}

impl Eq for Trigger<'_> {}

impl Ord for Trigger<'_> {
    fn cmp(&self, b: &Self) -> Ordering {
        self.tick();
        self.v.cmp(&b.v)
    }
}

impl PartialOrd for Trigger<'_> {
    fn partial_cmp(&self, b: &Self) -> Option<Ordering> {
        Some(self.cmp(b))
    }
}

#[test]
fn every_preparation_callback_precedes_publication() {
    for at in 1.. {
        let a = domain();
        let calls = Cell::new(0);
        let fail = Cell::new(0);
        let k = |v| Trigger {
            v,
            calls: &calls,
            fail: &fail,
        };
        let mut m = RangeMap::new_in(&a);
        m.try_assign(k(1)..k(8), k(0)).expect("build");
        calls.set(0);
        fail.set(at);
        let result = catch_unwind(AssertUnwindSafe(|| m.try_assign(k(3)..k(6), k(1))));
        fail.set(0);
        if let Ok(result) = result {
            result.expect("a successful callback sequence must commit");
            assert!(calls.get() < at);
            assert_eq!(m.segment_count(), 3);
            break;
        }
        assert!(
            m.segments()
                .map(|s| [s.start.v, s.end_exclusive.v, s.value.v])
                .eq([[1, 8, 0]])
        );
        drop(m);
        assert_eq!(a.inspect_stats().live_blocks(), Some(0));
    }
}

#[test]
fn cross_leaf_queries_and_dense_edits_pay_only_for_required_clones() {
    #[derive(Debug)]
    struct Payload<'a>(u32, &'a Cell<usize>);

    impl Clone for Payload<'_> {
        fn clone(&self) -> Self {
            self.1.set(self.1.get() + 1);
            Self(self.0, self.1)
        }
    }

    impl PartialEq for Payload<'_> {
        fn eq(&self, other: &Self) -> bool {
            self.0 == other.0
        }
    }

    impl Eq for Payload<'_> {}

    let copies = Cell::new(0);
    let a = FaultInjectingAllocator::new(HostSystem, None);
    let handles: &dyn Release = &a;
    let mut m = RangeMap::new_in(handles);
    let n = if cfg!(miri) { 40 } else { 180 };
    for i in 0..n {
        m.try_assign(4 * i..4 * i + 3, Payload(i, &copies))
            .expect("sparse");
    }
    let before = a.requests_seen();
    copies.set(0);
    let end = 4 * n - 7;
    assert_eq!(
        m.overlapping(&2..&end).expect("window").count(),
        (n - 1) as usize
    );
    assert_eq!(
        m.gaps_within(&2..&end).expect("gaps").count(),
        (n - 2) as usize
    );
    assert_eq!(m.value_at(&4).expect("point").0, 1);
    assert_eq!(a.requests_seen(), before);
    assert_eq!(copies.get(), 0);
    m.try_assign(2..end, Payload(n + 1, &copies))
        .expect("wide edit");
    assert_eq!(copies.get(), 2);
    assert_eq!(m.segment_count(), 4);
    assert_eq!(m.value_at(&end).expect("right residual").0, n - 2);
    assert_eq!(m.value_at(&2).expect("new owner").0, n + 1);
    m.try_erase(0..4 * n).expect("whole map erase");
    assert!(m.is_empty());
}

#[test]
fn budget_rejects_split_before_commit_on_either_resource_axis() {
    let bytes = {
        let a = Quota::new(HostSystem, QuotaLimits::new(usize::MAX, usize::MAX));
        let mut m = RangeMap::new_in(&a);
        m.try_assign(0..10, 4_u64).expect("original");
        a.stats().live_requested_bytes()
    };
    for (requested, access) in [(bytes, usize::MAX), (usize::MAX, bytes)] {
        let a =
            Quota::with_access_limit(HostSystem, QuotaLimits::new(requested, usize::MAX), access);
        let mut m = RangeMap::new_in(&a);
        m.try_assign(0..10, 4_u64).expect("original");
        let before = a.stats();
        m.try_erase(2..4).expect("spare leaf slots, no reservation");
        assert_eq!(a.stats(), before);
        assert!(
            m.segments()
                .map(|s| (*s.start..*s.end_exclusive, *s.value))
                .eq([(0..2, 4), (4..10, 4)])
        );
        for i in 1..63 {
            m.try_assign(16 * i..16 * i + 8, 4)
                .expect("fill the original leaf under the same limit");
        }
        let snapshots = m
            .segments()
            .map(|s| (*s.start..*s.end_exclusive, *s.value))
            .collect::<Vec<_>>();
        let err = m.try_erase(5..6).expect_err("a full leaf must split");
        assert_eq!(err.into_input(), 5..6);
        assert_eq!(
            before.live_requested_bytes(),
            a.stats().live_requested_bytes()
        );
        assert_eq!(
            before.live_accessible_bytes(),
            a.stats().live_accessible_bytes()
        );
        assert!(
            m.segments()
                .map(|s| (*s.start..*s.end_exclusive, *s.value))
                .eq(snapshots)
        );
        drop(m);
        assert_eq!(a.stats().live_requested_bytes(), 0);
        assert_eq!(a.stats().live_accessible_bytes(), 0);
    }
}

#[repr(align(64))]
#[derive(Clone, Debug, Eq, PartialEq)]
struct Wide([u8; 512]);

#[test]
fn high_alignment_and_wide_values_on_a_256k_worker_stack() {
    let run = || {
        let n = if cfg!(miri) { 20 } else { 96 };
        let mut m = RangeMap::new_in(HostSystem);
        for i in 0..n {
            m.try_assign(i * 4..i * 4 + 3, Wide([i as u8; 512]))
                .expect("insert");
        }
        m.try_assign(1..4 * n - 2, Wide([200; 512]))
            .expect("publish");
        assert_eq!(m.segment_count(), 3);
        assert_eq!(m.value_at(&2).expect("middle").0, [200; 512]);
    };
    if cfg!(miri) {
        run();
    } else {
        Builder::new()
            .stack_size(256 * 1024)
            .spawn(run)
            .expect("spawn")
            .join()
            .expect("join");
    }
}

#[test]
fn fused_gaps_stay_exhausted_when_query_cells_change() {
    let m = RangeMap::<Cell<i32>, (), _>::new_in(HostSystem);
    let lo = Cell::new(8);
    let hi = Cell::new(8);
    let mut gaps = m.gaps_within(&lo..&hi).expect("empty");
    assert!(gaps.next().is_none());
    lo.set(3);
    assert!(gaps.next().is_none());
    let mut single = m.gaps_within(&lo..&hi).expect("one gap");
    assert_eq!(single.next(), Some(&lo..&hi));
    hi.set(11);
    assert!(single.next().is_none());
}
