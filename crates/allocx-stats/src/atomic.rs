pub use allocx_observe::SnapshotError;

use core::{
    fmt,
    ptr::NonNull,
    sync::atomic::{AtomicUsize, Ordering::SeqCst},
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, ErrorFlags, InPlaceResize, Inspect, InspectNodeIndex,
    InspectOutput, MemoryStats, MemoryStatsParts, Release, ResizeRange, Trim, TrimError,
    TrimReport,
    grant::{GrantEndpoint, GrantGoal, RawGrant},
};
use allocx_observe::{Observer, Padded};

use crate::{AccessSnapshot, errors::ERROR_COUNTER_SPECS};

#[cfg(feature = "quota-lanes")]
use allocx_quota::{QuotaLane, ShardedQuota};

#[cfg(not(all(test, not(miri))))]
use core::sync::atomic::AtomicUsize as PeakWord;

#[cfg(all(test, not(miri)))]
use loom::{
    model::Builder,
    sync::{Arc, atomic::AtomicUsize as PeakWord},
    thread,
};

const RESIZE: usize = 0;
const IN_PLACE: usize = 1;
const TRIM: usize = 2;
const FIRST_CATEGORY: usize = 3;
const EVENTS: usize = FIRST_CATEGORY + ERROR_COUNTER_SPECS.len();
const OPERATIONS: [&str; FIRST_CATEGORY] = [
    "allocx-stats::resize_failures",
    "allocx-stats::in_place_resize_failures",
    "allocx-stats::trim_failures",
];

/// Chooses between fully local successful writes and globally ordered peaks.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PeakMode {
    /// No global updates. The peak is unavailable, not zero.
    #[default]
    Off,
    /// Linearize logical byte deltas on a shared word and record its high water mark.
    /// This includes requests whose inner release returned but is not yet charged.
    Exact,
}

/// The zero-lane constructor failure, retaining the original allocator.
pub struct StatsInitError<A>(A);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Count {
    value: usize,
    saturated: bool,
}

/// A coherent node-local result, including the same failure categories as Stats.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AtomicSnapshot {
    access: AccessSnapshot,
    stats: MemoryStats,
    events: [Count; EVENTS],
}

struct Counter {
    value: AtomicUsize,
    overflow: AtomicUsize,
}

struct Record {
    access: AtomicUsize,
    bytes: AtomicUsize,
    blocks: AtomicUsize,
    failures: Counter,
    events: [Counter; EVENTS],
}

struct Peak {
    live: PeakWord,
    high: PeakWord,
    saturated: PeakWord,
}

struct Accounting<const N: usize> {
    observer: Observer<N>,
    records: [Padded<Record>; N],
    peak: Option<Peak>,
    access_peak: Option<Peak>,
}

/// Atomic statistics with explicit lane selection. An allocation may be
/// released or resized on any lane of this same instance. Root calls use
/// lane zero. A shared snapshot can fail under load; writers never wait for it.
///
/// The wrapped allocator must be Sync for concurrent use. This wrapper
/// neither locks it nor exposes a path that can bypass the accounting.
pub struct AtomicStats<A: Release, const N: usize = 1> {
    inner: A,
    accounting: Accounting<N>,
}

/// A borrowed lane. The inner handle is a borrow of the same domain or
/// a matching quota lane, never a clone of the allocation domain.
pub struct StatsLane<'a, A: Release, const N: usize> {
    inner: A,
    accounting: &'a Accounting<N>,
    index: usize,
}

impl<A> StatsInitError<A> {
    /// Recovers the allocator after a zero-lane construction attempt.
    pub fn into_inner(self) -> A {
        self.0
    }
}

impl<A> fmt::Debug for StatsInitError<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StatsInitError: at least one lane is required")
    }
}

impl Count {
    fn add(&mut self, counter: &Counter) {
        let (total, overflow) = self.value.overflowing_add(counter.value.load(SeqCst));
        self.saturated |= overflow || counter.overflow.load(SeqCst) != 0;
        self.value = if self.saturated { usize::MAX } else { total };
    }
}

impl AtomicSnapshot {
    /// Complete access totals under the same validated snapshot. Peaks
    /// update independently from request peaks, and may be unavailable.
    pub const fn access_snapshot(&self) -> AccessSnapshot {
        self.access
    }

    /// Live, peak and failed-request totals. Peak is None in the local-only mode.
    pub const fn stats(&self) -> MemoryStats {
        self.stats
    }

    /// Failed moving or general resize operations, not allocation failures.
    pub const fn resize_failures(&self) -> usize {
        self.events[RESIZE].value
    }

    /// Failed address-preserving operations.
    pub const fn in_place_resize_failures(&self) -> usize {
        self.events[IN_PLACE].value
    }

    /// Failed trim calls (including failures with partial progress).
    pub const fn trim_failures(&self) -> usize {
        self.events[TRIM].value
    }

    /// Count of final allocation errors containing one specific category.
    /// Unknown flags or combinations do not designate a single counter.
    pub fn failed_category(&self, flag: ErrorFlags) -> Option<usize> {
        ERROR_COUNTER_SPECS
            .iter()
            .position(|spec| spec.flag == flag)
            .map(|index| self.events[FIRST_CATEGORY + index].value)
    }

    fn append(&self, node: InspectNodeIndex, output: &mut InspectOutput<'_>) {
        let names = OPERATIONS
            .into_iter()
            .chain(ERROR_COUNTER_SPECS.iter().map(|spec| spec.name));
        for (name, count) in names.zip(self.events) {
            output.push_counter(node, name, count.value, count.saturated);
        }
    }
}

impl Counter {
    const fn new() -> Self {
        Self {
            value: AtomicUsize::new(0),
            overflow: AtomicUsize::new(0),
        }
    }

    fn increment(&self) {
        let mut old = self.value.load(SeqCst);
        loop {
            let Some(next) = old.checked_add(1) else {
                self.overflow.store(1, SeqCst);
                break;
            };
            match self.value.compare_exchange(old, next, SeqCst, SeqCst) {
                Ok(_) => break,
                Err(actual) => old = actual,
            }
        }
    }
}

impl Record {
    const fn new() -> Self {
        Self {
            bytes: AtomicUsize::new(0),
            access: AtomicUsize::new(0),
            blocks: AtomicUsize::new(0),
            failures: Counter::new(),
            events: [const { Counter::new() }; EVENTS],
        }
    }

    fn failed(&self, error: AllocError) {
        self.failures.increment();
        for (event, spec) in self
            .events
            .iter()
            .skip(FIRST_CATEGORY)
            .zip(ERROR_COUNTER_SPECS)
        {
            if error.flags().contains(spec.flag) {
                event.increment();
            }
        }
    }
}

impl Peak {
    #[cfg(not(all(test, not(miri))))]
    const fn new() -> Self {
        Self {
            live: PeakWord::new(0),
            high: PeakWord::new(0),
            saturated: PeakWord::new(0),
        }
    }

    #[cfg(all(test, not(miri)))]
    fn new() -> Self {
        Self {
            live: PeakWord::new(0),
            high: PeakWord::new(0),
            saturated: PeakWord::new(0),
        }
    }

    fn change(&self, before: usize, after: usize) {
        let mut old = self.live.load(SeqCst);
        while self.saturated.load(SeqCst) == 0 {
            let next = old.checked_sub(before).and_then(|n| n.checked_add(after));
            // Confirm even an overflow against the current word. The sticky
            // flag wins over late writers; the live snapshot is independent.
            match self
                .live
                .compare_exchange(old, next.unwrap_or(old), SeqCst, SeqCst)
            {
                Ok(_) => {
                    if let Some(total) = next {
                        // Capture our own transition, not a later live load
                        // that may already reflect a concurrent release.
                        if total > self.high.load(SeqCst) {
                            self.high.fetch_max(total, SeqCst);
                        }
                    } else {
                        self.saturated.store(1, SeqCst);
                    }
                    break;
                }
                Err(actual) => old = actual,
            }
        }
    }

    fn read(&self) -> Count {
        let saturated = self.saturated.load(SeqCst) != 0;
        Count {
            value: if saturated {
                usize::MAX
            } else {
                self.high.load(SeqCst)
            },
            saturated,
        }
    }
}

impl<const N: usize> Accounting<N> {
    fn change(&self, record: &Record, before: usize, after: usize) {
        self.request_change(record, before, after);
        self.access_change(record, before, after);
    }

    fn access_change(&self, record: &Record, before: usize, after: usize) {
        if before != after {
            record.access.fetch_add(after.wrapping_sub(before), SeqCst);
            if let Some(peak) = &self.access_peak {
                peak.change(before, after);
            }
        }
    }

    fn request_change(&self, record: &Record, before: usize, after: usize) {
        if before == after {
            return;
        }
        // Each lane is a residue, not a local live count. A release on a
        // different lane must be able to subtract from zero. Only a validated
        // quiescent sum represents actual live bytes, which fit in one word
        // by the flat-address, disjoint, non-null allocation contract.
        record.bytes.fetch_add(after.wrapping_sub(before), SeqCst);
        if let Some(peak) = &self.peak {
            peak.change(before, after);
        }
    }

    fn read(&self) -> AtomicSnapshot {
        let mut bytes = 0_usize;
        let mut accessible = 0_usize;
        let mut blocks = 0_usize;
        let mut failures = Count::default();
        let mut events = [Count::default(); EVENTS];
        for lane in &self.records {
            let data = lane.get();
            bytes = bytes.wrapping_add(data.bytes.load(SeqCst));
            accessible = accessible.wrapping_add(data.access.load(SeqCst));
            blocks = blocks.wrapping_add(data.blocks.load(SeqCst));
            failures.add(&data.failures);
            for (total, event) in events.iter_mut().zip(&data.events) {
                total.add(event);
            }
        }
        let peak = self.peak.as_ref().map(Peak::read);
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_requested_bytes: Some(bytes),
            live_blocks: Some(blocks),
            peak_live_bytes: peak.map(|p| p.value),
            failed_requests: Some(failures.value),
            counters_saturated: failures.saturated
                || peak.is_some_and(|p| p.saturated)
                || events.iter().any(|e| e.saturated),
            ..MemoryStatsParts::default()
        });
        let access = AccessSnapshot {
            live_bytes: Some(accessible),
            slack_bytes: accessible.checked_sub(bytes),
            peak_bytes: self
                .access_peak
                .as_ref()
                .map(Peak::read)
                .filter(|p| !p.saturated)
                .map(|p| p.value),
        };
        AtomicSnapshot {
            stats,
            events,
            access,
        }
    }

    fn try_snapshot(&self) -> Result<AtomicSnapshot, SnapshotError> {
        self.observer.try_read(|| self.read())
    }

    fn lane<A: Release>(&self, inner: A, index: usize) -> StatsLane<'_, A, N> {
        StatsLane {
            inner,
            accounting: self,
            index,
        }
    }
}

impl<A: Release, const N: usize> AtomicStats<A, N> {
    /// Creates inline records. A zero lane count is rejected with the original handle.
    #[cfg(not(all(test, not(miri))))]
    pub const fn try_new(inner: A, mode: PeakMode) -> Result<Self, StatsInitError<A>> {
        if N == 0 {
            return Err(StatsInitError(inner));
        }
        let peak = match mode {
            PeakMode::Off => None,
            PeakMode::Exact => Some(Peak::new()),
        };
        Ok(Self {
            inner,
            accounting: Accounting {
                observer: Observer::new(),
                records: [const { Padded::new(Record::new()) }; N],
                access_peak: match mode {
                    PeakMode::Off => None,
                    PeakMode::Exact => Some(Peak::new()),
                },
                peak,
            },
        })
    }

    #[cfg(all(test, not(miri)))]
    pub fn try_new(inner: A, mode: PeakMode) -> Result<Self, StatsInitError<A>> {
        if N == 0 {
            return Err(StatsInitError(inner));
        }
        let peak = match mode {
            PeakMode::Off => None,
            PeakMode::Exact => Some(Peak::new()),
        };
        Ok(Self {
            inner,
            accounting: Accounting {
                observer: Observer::new(),
                records: [const { Padded::new(Record::new()) }; N],
                access_peak: match mode {
                    PeakMode::Off => None,
                    PeakMode::Exact => Some(Peak::new()),
                },
                peak,
            },
        })
    }

    /// Chooses only the statistics lane. The inner allocator is unchanged.
    pub fn lane(&self, index: usize) -> Option<StatsLane<'_, &A, N>> {
        (index < N).then(|| self.accounting.lane(&self.inner, index))
    }

    fn first(&self) -> StatsLane<'_, &A, N> {
        self.accounting.lane(&self.inner, 0)
    }

    /// Returns a single coherent node snapshot or fails without retrying.
    pub fn try_snapshot(&self) -> Result<AtomicSnapshot, SnapshotError> {
        self.accounting.try_snapshot()
    }

    /// Obtains an exact exclusive reading and re-enables disabled observers.
    pub fn snapshot_mut(&mut self) -> AtomicSnapshot {
        self.accounting.observer.reset();
        self.accounting.read()
    }
}

#[cfg(feature = "quota-lanes")]
impl<A: Release, const N: usize> AtomicStats<ShardedQuota<A, N>, N> {
    /// Selects both the outer statistics and the inner quota lane. All
    /// handles remain in the same allocation domain, even across workers.
    pub fn quota_lane(&self, index: usize) -> Option<StatsLane<'_, QuotaLane<'_, A, N>, N>> {
        self.inner
            .lane(index)
            .map(|inner| self.accounting.lane(inner, index))
    }
}

impl<A: Release, const N: usize> StatsLane<'_, A, N> {
    fn resize<T>(
        &self,
        old: AllocRequest,
        new: AllocRequest,
        event: usize,
        run: impl FnOnce() -> Result<T, AllocError>,
    ) -> Result<T, AllocError> {
        let _write = self.accounting.observer.write(self.index);
        let record = self.accounting.records[self.index].get();
        let result = run();
        if result.is_ok() {
            self.accounting
                .change(record, old.layout().size(), new.layout().size());
        } else {
            record.events[event].increment();
        }
        result
    }
}

// SAFETY: Same domain and request as the inner allocation, with no failure
// point between acquiring a block and returning it (C1–C4, C7, C10–C11).
unsafe impl<A: Release, const N: usize> Allocate for StatsLane<'_, A, N> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let _write = self.accounting.observer.write(self.index);
        let record = self.accounting.records[self.index].get();
        let result = self.inner.try_allocate(request);
        match result {
            Ok(_) => {
                self.accounting.change(record, 0, request.layout().size());
                record.blocks.fetch_add(1, SeqCst);
            }
            Err(error) => record.failed(error),
        }
        result
    }
}

// SAFETY: The inner handle always borrows the same domain. No pointer or
// mapping is reconstructed from the accounting data (C5–C8, C10–C11).
unsafe impl<A: Release, const N: usize> Release for StatsLane<'_, A, N> {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        let _write = self.accounting.observer.write(self.index);
        let record = self.accounting.records[self.index].get();
        // SAFETY: The caller supplies the unique owner with this exact layout.
        unsafe { self.inner.release(pointer, request) };
        self.accounting.change(record, request.layout().size(), 0);
        record.blocks.fetch_sub(1, SeqCst);
    }

    unsafe fn try_resize(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        self.resize(old, new, RESIZE, || {
            // SAFETY: Pass all ranges and the unique owner through exactly once.
            unsafe { self.inner.try_resize(pointer, old, new, ranges) }
        })
    }
}

// SAFETY: In-place resize updates metrics only after inner success.
unsafe impl<A: InPlaceResize, const N: usize> InPlaceResize for StatsLane<'_, A, N> {
    unsafe fn try_resize_in_place(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<(), AllocError> {
        self.resize(old, new, IN_PLACE, || {
            // SAFETY: Only the original inner domain handles the request.
            unsafe { self.inner.try_resize_in_place(pointer, old, new) }
        })
    }
}

// SAFETY: The observer covers the entire forwarded operation. Requests
// and access are separately charged from the same original grant.
unsafe impl<A: GrantEndpoint, const N: usize> GrantEndpoint for StatsLane<'_, A, N> {
    unsafe fn try_allocate_grant(&self, goal: GrantGoal) -> Result<RawGrant, AllocError> {
        let _write = self.accounting.observer.write(self.index);
        let record = self.accounting.records[self.index].get();
        // SAFETY: Forward the complete result through the original lane.
        let result = unsafe { self.inner.try_allocate_grant(goal) };
        match &result {
            Ok(current) => {
                self.accounting
                    .request_change(record, 0, current.request().layout().size());
                self.accounting
                    .access_change(record, 0, current.granted_len());
                record.blocks.fetch_add(1, SeqCst);
            }
            Err(error) => record.failed(*error),
        }
        result
    }

    unsafe fn release_grant(&self, current: RawGrant) {
        let _write = self.accounting.observer.write(self.index);
        let record = self.accounting.records[self.index].get();
        let old = current.request();
        let before = current.granted_len();
        // SAFETY: The issuing domain is shared by all lanes.
        unsafe { self.inner.release_grant(current) };
        self.accounting
            .request_change(record, old.layout().size(), 0);
        self.accounting.access_change(record, before, 0);
        record.blocks.fetch_sub(1, SeqCst);
    }

    unsafe fn try_resize_grant(
        &self,
        current: &mut RawGrant,
        goal: GrantGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        let _write = self.accounting.observer.write(self.index);
        let record = self.accounting.records[self.index].get();
        let old = current.request();
        let before = current.granted_len();
        // SAFETY: One complete mapping; no change to the underlying domain.
        let result = unsafe { self.inner.try_resize_grant(current, goal, ranges) };
        if result.is_ok() {
            self.accounting.request_change(
                record,
                old.layout().size(),
                current.request().layout().size(),
            );
            self.accounting
                .access_change(record, before, current.granted_len());
        } else {
            record.events[RESIZE].increment();
        }
        result
    }
}

// SAFETY: Root calls use lane zero with the same immutable endpoint.
unsafe impl<A: GrantEndpoint, const N: usize> GrantEndpoint for AtomicStats<A, N> {
    unsafe fn try_allocate_grant(&self, goal: GrantGoal) -> Result<RawGrant, AllocError> {
        // SAFETY: Forward the complete grant.
        unsafe { self.first().try_allocate_grant(goal) }
    }

    unsafe fn release_grant(&self, current: RawGrant) {
        // SAFETY: All lanes accept the same grants.
        unsafe { self.first().release_grant(current) };
    }

    unsafe fn try_resize_grant(
        &self,
        current: &mut RawGrant,
        goal: GrantGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        // SAFETY: Unchanged owner and mapping.
        unsafe { self.first().try_resize_grant(current, goal, ranges) }
    }
}

// SAFETY: N is nonzero; root calls are identical to calls on lane zero.
unsafe impl<A: Release, const N: usize> Allocate for AtomicStats<A, N> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.first().try_allocate(request)
    }
}

// SAFETY: Equivalent root and lane handles preserve the allocation domain.
unsafe impl<A: Release, const N: usize> Release for AtomicStats<A, N> {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller's unique owner and exact request are unchanged.
        unsafe { self.first().release(pointer, request) }
    }

    unsafe fn try_resize(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: Forward the unique block with the complete original mapping.
        unsafe { self.first().try_resize(pointer, old, new, ranges) }
    }
}

// SAFETY: Forwards this capability only to an in-place capable allocator.
unsafe impl<A: InPlaceResize, const N: usize> InPlaceResize for AtomicStats<A, N> {
    unsafe fn try_resize_in_place(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
    ) -> Result<(), AllocError> {
        // SAFETY: Same domain, pointer and resize preconditions.
        unsafe { self.first().try_resize_in_place(pointer, old, new) }
    }
}

// SAFETY: Exclusive maintenance cannot race a lane; does not affect live blocks.
unsafe impl<A: Trim, const N: usize> Trim for AtomicStats<A, N> {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        let result = self.inner.try_trim(target_bytes);
        if result.is_err() {
            self.accounting.records[0].get().events[TRIM].increment();
        }
        result
    }
}

impl<A: Release + Inspect, const N: usize> Inspect for StatsLane<'_, A, N> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let attempt = self.accounting.try_snapshot();
        let sample = attempt.ok();
        let stats = sample.map(|s| s.stats()).unwrap_or_default();
        let Some(node) = output.push_node("allocx-stats::AtomicStats", None, parent, stats) else {
            return;
        };
        #[cfg(feature = "inspect-ext")]
        {
            use crate::diag::SNAPSHOT;
            use allocx_core::diagnostics::{
                Reading::{Exact, Unavailable},
                Reason, Window,
            };
            output.record(
                node,
                &SNAPSHOT,
                match attempt {
                    Ok(_) => Exact(1),
                    Err(SnapshotError::Busy) => Unavailable(Reason::Busy),
                    Err(SnapshotError::Disabled) => Unavailable(Reason::Disabled),
                    Err(SnapshotError::Corrupt) => Unavailable(Reason::InvalidState),
                },
                Window::Node,
            );
        }
        if let Some(value) = sample {
            value.append(node, output);
        } else {
            output.push_counter(node, "allocx-stats::snapshot_available", 0, false);
        }
        self.inner.inspect(output, Some(node));
    }
}

impl<A: Release + Inspect, const N: usize> Inspect for AtomicStats<A, N> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        self.first().inspect(output, parent);
    }
}

#[cfg(all(test, not(miri)))]
#[test]
fn loom_peak_does_not_lose_an_intervening_release() {
    let mut builder = Builder::new();
    builder.preemption_bound = Some(2);
    builder.check(|| {
        let peak = Arc::new(Peak::new());
        peak.change(0, 5);
        let copy = peak.clone();
        let worker = thread::spawn(move || copy.change(5, 0));
        peak.change(0, 7);
        worker.join().expect("release");
        assert_eq!(peak.live.load(SeqCst), 7);
        assert!(matches!(peak.read().value, 7 | 12));
    });
}

#[cfg(all(test, not(miri)))]
#[test]
fn loom_peak_overflow_is_sticky_despite_concurrent_subtraction() {
    let mut builder = Builder::new();
    builder.preemption_bound = Some(2);
    builder.check(|| {
        let peak = Arc::new(Peak::new());
        peak.change(0, usize::MAX);
        assert!(!peak.read().saturated);
        peak.change(0, 1);
        let copy = peak.clone();
        let worker = thread::spawn(move || copy.change(usize::MAX, 0));
        peak.change(1, 0);
        worker.join().expect("worker");
        assert!(peak.read().saturated);
        assert_eq!(peak.read().value, usize::MAX);
    });
}

#[cfg(test)]
#[test]
fn individual_and_aggregate_overflow_are_distinct_from_reaching_max() {
    let record = Record::new();
    for counter in record.events.iter().chain([&record.failures]) {
        counter.value.store(usize::MAX - 1, SeqCst);
        counter.increment();
        let mut count = Count::default();
        count.add(counter);
        assert_eq!(count.value, usize::MAX);
        assert!(!count.saturated);
        count.add(counter);
        assert!(count.saturated);
        counter.increment();
        let mut count = Count::default();
        count.add(counter);
        assert!(count.saturated);
        assert_eq!(count.value, usize::MAX);
    }
}

#[cfg(test)]
#[test]
fn opposite_lane_residues_cancel_across_word_and_small_width_wraps() {
    let state = Accounting::<2> {
        observer: Observer::new(),
        records: [const { Padded::new(Record::new()) }; 2],
        peak: None,
        access_peak: None,
    };
    let out = state.records[0].get();
    let back = state.records[1].get();
    // Equivalent to a long history of first-lane allocations returned on
    // the other lane. The starting sum is zero in both residue rings.
    out.bytes.store(usize::MAX - 3, SeqCst);
    back.bytes.store(4, SeqCst);
    out.blocks.store(usize::MAX - 1, SeqCst);
    back.blocks.store(2, SeqCst);
    for step in 0..96 {
        let size = step % 11 + 1;
        state.change(out, 0, size);
        out.blocks.fetch_add(1, SeqCst);
        let stats = state.try_snapshot().expect("live").stats();
        assert_eq!(stats.live_requested_bytes(), Some(size));
        assert_eq!(stats.live_blocks(), Some(1));
        assert_eq!(
            (out.bytes.load(SeqCst) % 16 + back.bytes.load(SeqCst) % 16) % 16,
            size
        );
        state.change(back, size, 0);
        back.blocks.fetch_sub(1, SeqCst);
        let idle = state.try_snapshot().expect("idle").stats();
        assert_eq!(idle.live_requested_bytes(), Some(0));
        assert_eq!(idle.live_blocks(), Some(0));
        assert!(!idle.counters_saturated());
    }
}
