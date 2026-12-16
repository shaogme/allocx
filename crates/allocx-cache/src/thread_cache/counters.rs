use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use allocx_core::{
    InspectCounterSpec, InspectNodeIndex, InspectOutput, MemoryStats, MemoryStatsParts,
};

use super::budget::Ledger;

#[cfg(feature = "inspect-ext")]
use super::class::ThreadCacheClass;
#[cfg(feature = "inspect-ext")]
use allocx_core::diagnostics::{AtomicEvent, Reading, Reason};

// No callbacks: both the zero-state and experimental per-class policy
// are sealed. Events live in the static handle, not in individual TLS slots.
mod sealed {
    #[cfg(feature = "inspect-ext")]
    use allocx_core::diagnostics::Reading;

    pub trait Policy<const C: usize> {
        fn new() -> Self;

        fn event(&self, class: usize, index: usize);

        #[cfg(feature = "inspect-ext")]
        fn read(&self, class: usize, index: usize) -> Reading;
    }
}
/// Sealed policy for optional per-class event meters in ThreadCache.
/// The built-in policies add neither allocation nor a new ownership domain.
pub trait ClassInstrumentation<const C: usize>: sealed::Policy<C> + Send + Sync + 'static {}

/// Default policy. Stores no per-class event counters and reports them disabled.
pub struct NoClassEvents;

impl<const C: usize> ClassInstrumentation<C> for NoClassEvents {}

impl<const C: usize> sealed::Policy<C> for NoClassEvents {
    fn new() -> Self {
        Self
    }

    #[inline(always)]
    fn event(&self, _: usize, _: usize) {}

    #[cfg(feature = "inspect-ext")]
    fn read(&self, _: usize, _: usize) -> Reading {
        Reading::Unavailable(Reason::Disabled)
    }
}

#[cfg(feature = "inspect-ext")]
/// Experimental. Seven bounded, non-blocking event meters per class.
/// Counts never determine storage admission or ownership.
pub struct ClassEvents<const C: usize>([[AtomicEvent; 7]; C]);

#[cfg(feature = "inspect-ext")]
impl<const C: usize> ClassInstrumentation<C> for ClassEvents<C> {}

#[cfg(feature = "inspect-ext")]
impl<const C: usize> sealed::Policy<C> for ClassEvents<C> {
    fn new() -> Self {
        Self([const { [const { AtomicEvent::empty() }; 7] }; C])
    }

    fn event(&self, class: usize, index: usize) {
        self.0[class][index].add(1);
    }

    fn read(&self, class: usize, index: usize) -> Reading {
        self.0[class][index].read()
    }
}
#[cfg(feature = "inspect-ext")]
mod metric_defs {
    use allocx_core::diagnostic_metrics;

    diagnostic_metrics! {"allocx-cache";
        HITS:"class_hits",Counter,Calls,Class,SinceInit;
        MISSES:"class_misses",Counter,Calls,Class,SinceInit;
        BYPASS:"class_context_bypass",Counter,Calls,Class,SinceInit;
        NO_CONTEXT:"return_no_context",Counter,Calls,Class,SinceInit;
        ORIGIN_BYPASS:"return_origin_bypass",Counter,Calls,Class,SinceInit;
        OTHER_REGISTRATION:"return_other_registration",Counter,Calls,Class,SinceInit;
        REJECTED:"return_same_rejected",Counter,Calls,Class,SinceInit;
        CACHED:"class_cached_bytes",Gauge,Bytes,Class,Current;
        CHARGED:"class_charged_bytes",Gauge,Bytes,Class,Current;
        CLASS_REJECTED:"class_rejected",Counter,Events,Class,SinceInit;
        RETURNING:"returning_bytes",Gauge,Bytes,Scalar,Current;
    }
}

#[cfg(feature = "inspect-ext")]
/// Per-class cache events and retention. Independent atomic reads do not
/// form one snapshot. At quiescence, hit rate uses `hits / (hits + misses)`;
/// context bypass is a subset of misses. Return-reason fields are disjoint,
/// and returning bytes are not counted as cached bytes.
pub mod diag {
    pub use super::metric_defs::{
        BYPASS, CACHED, CHARGED, CLASS_REJECTED, HITS, MISSES, NO_CONTEXT, ORIGIN_BYPASS,
        OTHER_REGISTRATION, REJECTED, RETURNING,
    };
}

/// Independently sampled values. Take a quiescent reading to compare multiple counters.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CacheSnapshot<const C: usize> {
    /// Cached backing bytes, including detached blocks until upstream release returns.
    pub retained_bytes: usize,
    /// Tickets reserved against the instance limit; includes empty credits and in-flight work.
    pub charged_bytes: Option<usize>,
    /// Per-class charges. May include unpaired claims; zero when budgeting is disabled.
    pub class_charged: [usize; C],
    /// Bytes reserved locally without an associated block.
    pub credit_bytes: usize,
    /// Bytes currently being returned to the upstream.
    pub returning_bytes: usize,
    /// Blocks still in the local tables, including tables awaiting cleanup.
    pub cached_blocks: [usize; C],
    /// Is the automatic pressure signal set?
    pub pressure: bool,
    /// Last manual reclaim generation.
    pub epoch: usize,
    /// Automatic pressure transitions. Saturates rather than wrapping.
    pub pressure_epoch: usize,
    /// Number of instance-level reservation CAS attempts.
    pub budget_attempts: usize,
    /// Rejected instance-level reservations, including rejected batches.
    pub rejected: usize,
    /// Per-class rejections before any instance reservation.
    pub class_rejected: [usize; C],
    /// Number of allocations served from a local table.
    pub hits: usize,
    /// Matched requests not served from a table.
    pub misses: usize,
    /// Matched allocation requests without a usable local context.
    pub tls_fallback: usize,
    /// Returns bypassing a current registration due to a different or absent generation.
    pub foreign_returns: usize,
    /// Extra blocks successfully prefetched.
    pub refilled: usize,
    /// Invalid header or state detected. These blocks are never freed speculatively.
    pub quarantined_blocks: usize,
    /// Explicit ownership transfers to the optional retirement service.
    pub handoffs: usize,
    /// Registration slots permanently disabled after a failed transition.
    pub quarantined_slots: usize,
    /// Registration slots permanently burned at generation exhaustion.
    pub exhausted_slots: usize,
    /// The accounting protocol detected internal corruption; stop admitting new blocks.
    pub faulted: bool,
    /// One or more diagnostic event counters saturated.
    pub saturated: bool,
}

pub(super) struct Counters<const C: usize> {
    cached: [AtomicUsize; C],
    retained: AtomicUsize,
    credits: AtomicUsize,
    returning: AtomicUsize,
    hits: AtomicUsize,
    misses: AtomicUsize,
    bypass: AtomicUsize,
    foreign: AtomicUsize,
    refilled: AtomicUsize,
    corrupt: AtomicUsize,
    handed_off: AtomicUsize,
    isolated: AtomicUsize,
    exhausted: AtomicUsize,
    saturated: AtomicBool,
}

impl<const C: usize> Counters<C> {
    #[cfg(feature = "inspect-ext")]
    pub(super) fn export(
        events: &impl ClassInstrumentation<C>,
        classes: &[ThreadCacheClass; C],
        snap: &CacheSnapshot<C>,
        out: &mut InspectOutput<'_>,
        node: InspectNodeIndex,
    ) {
        use allocx_core::diagnostics::{
            Cost,
            Reading::{Exact, LowerBound, Unavailable},
            Window::Independent,
        };
        use diag::{
            BYPASS, CACHED, CHARGED, CLASS_REJECTED, HITS, MISSES, NO_CONTEXT, ORIGIN_BYPASS,
            OTHER_REGISTRATION, REJECTED, RETURNING,
        };
        let fields = [
            &HITS,
            &MISSES,
            &BYPASS,
            &NO_CONTEXT,
            &ORIGIN_BYPASS,
            &OTHER_REGISTRATION,
            &REJECTED,
            &CACHED,
            &CHARGED,
            &CLASS_REJECTED,
        ];
        out.record(node, &RETURNING, Exact(snap.returning_bytes), Independent);
        for (i, class) in classes.iter().enumerate() {
            if !out.class_fits(&fields) {
                break;
            }
            for (j, def) in fields.iter().enumerate() {
                if let Some(batch) = out.prepare(node, def, 1, Cost::Cheap) {
                    let value = match j {
                        7 => Reading::checked(
                            snap.cached_blocks[i]
                                .checked_mul(class.storage_request().layout().size()),
                        ),
                        8 | 9 if snap.charged_bytes.is_none() => Unavailable(Reason::Disabled),
                        8 => Exact(snap.class_charged[i]),
                        9 if snap.class_rejected[i] == usize::MAX && snap.saturated => {
                            LowerBound(usize::MAX)
                        }
                        9 => Exact(snap.class_rejected[i]),
                        _ => events.read(i, j),
                    };
                    batch.indexed(i, value, Independent);
                }
            }
        }
    }

    pub(super) const fn new() -> Self {
        Self {
            cached: [const { AtomicUsize::new(0) }; C],
            retained: AtomicUsize::new(0),
            credits: AtomicUsize::new(0),
            returning: AtomicUsize::new(0),
            hits: AtomicUsize::new(0),
            misses: AtomicUsize::new(0),
            bypass: AtomicUsize::new(0),
            foreign: AtomicUsize::new(0),
            refilled: AtomicUsize::new(0),
            corrupt: AtomicUsize::new(0),
            handed_off: AtomicUsize::new(0),
            isolated: AtomicUsize::new(0),
            exhausted: AtomicUsize::new(0),
            saturated: AtomicBool::new(false),
        }
    }

    fn increment(&self, counter: &AtomicUsize) {
        if counter
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .is_err()
        {
            self.saturated.store(true, Ordering::Relaxed);
        }
    }

    // Gauges are bounded by the constructor's checked registry capacity. Their updates
    // precede any publication of a slot that could allow a second party to remove it.
    pub(super) fn store(&self, index: usize, bytes: usize) {
        self.retained.fetch_add(bytes, Ordering::Relaxed);
        self.cached[index].fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn remove(&self, index: usize) {
        self.cached[index].fetch_sub(1, Ordering::Relaxed);
    }

    pub(super) fn consume(&self, bytes: usize) {
        self.retained.fetch_sub(bytes, Ordering::Relaxed);
    }

    pub(super) fn start_return(&self, bytes: usize) {
        self.returning.fetch_add(bytes, Ordering::Relaxed);
    }

    pub(super) fn end_return(&self, bytes: usize) {
        self.returning.fetch_sub(bytes, Ordering::Relaxed);
        self.consume(bytes);
    }

    pub(super) fn add_credit(&self, bytes: usize) {
        self.credits.fetch_add(bytes, Ordering::Relaxed);
    }

    pub(super) fn take_credit(&self, bytes: usize) {
        self.credits.fetch_sub(bytes, Ordering::Relaxed);
    }

    pub(super) fn hit(&self) {
        self.increment(&self.hits);
    }

    pub(super) fn miss(&self, bypass: bool) {
        self.increment(&self.misses);
        if bypass {
            self.increment(&self.bypass);
        }
    }

    pub(super) fn foreign(&self) {
        self.increment(&self.foreign);
    }

    pub(super) fn refilled(&self) {
        self.increment(&self.refilled);
    }

    pub(super) fn corrupt(&self) {
        self.increment(&self.corrupt);
    }

    pub(super) fn isolate(&self) {
        self.increment(&self.isolated);
    }

    pub(super) fn exhausted(&self) {
        self.increment(&self.exhausted);
    }

    #[cfg(feature = "managed-retire")]
    pub(super) fn handoff(&self) {
        self.increment(&self.handed_off);
    }

    pub(super) fn snapshot(&self, ledger: &Ledger<C>) -> CacheSnapshot<C> {
        let load = |word: &AtomicUsize| word.load(Ordering::Relaxed);
        let mut cached_blocks = [0; C];
        for (i, entry) in cached_blocks.iter_mut().enumerate() {
            *entry = load(&self.cached[i]);
        }
        let rejected = ledger.rejects();
        let class_rejected = ledger.class_rejections();
        let budget_attempts = ledger.attempts();
        CacheSnapshot {
            retained_bytes: load(&self.retained),
            charged_bytes: ledger.charged(),
            class_charged: ledger.charges_by_class(),
            credit_bytes: load(&self.credits),
            returning_bytes: load(&self.returning),
            cached_blocks,
            pressure: ledger.pressure(),
            epoch: ledger.epoch(),
            pressure_epoch: ledger.pressure_epoch(),
            budget_attempts,
            rejected,
            class_rejected,
            hits: load(&self.hits),
            misses: load(&self.misses),
            tls_fallback: load(&self.bypass),
            foreign_returns: load(&self.foreign),
            refilled: load(&self.refilled),
            quarantined_blocks: load(&self.corrupt),
            handoffs: load(&self.handed_off),
            quarantined_slots: load(&self.isolated),
            exhausted_slots: load(&self.exhausted),
            faulted: ledger.faulted(),
            saturated: self.saturated.load(Ordering::Relaxed)
                || rejected == usize::MAX
                || class_rejected.contains(&usize::MAX)
                || budget_attempts == usize::MAX,
        }
    }

    pub(super) fn inspect(
        &self,
        snap: &CacheSnapshot<C>,
        output: &mut InspectOutput<'_>,
        parent: Option<InspectNodeIndex>,
    ) -> Option<InspectNodeIndex> {
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            retained_bytes: Some(snap.retained_bytes),
            counters_saturated: snap.saturated,
            ..MemoryStatsParts::default()
        });
        let node = output.push_node("allocx-cache::ThreadCache", None, parent, stats)?;
        for (index, count) in snap.cached_blocks.iter().enumerate() {
            output.push_indexed_counter(
                node,
                InspectCounterSpec::new(Some(index), "allocx-cache::cached_blocks", *count, false),
            );
        }
        for (name, value) in [
            ("allocx-cache::hits", snap.hits),
            ("allocx-cache::misses", snap.misses),
            ("allocx-cache::tls_fallback", snap.tls_fallback),
            ("allocx-cache::foreign_returns", snap.foreign_returns),
            ("allocx-cache::refilled", snap.refilled),
            ("allocx-cache::quarantined_blocks", snap.quarantined_blocks),
            ("allocx-cache::quarantined_slots", snap.quarantined_slots),
            ("allocx-cache::exhausted_slots", snap.exhausted_slots),
            ("allocx-cache::handoffs", snap.handoffs),
        ] {
            output.push_counter(node, name, value, snap.saturated && value == usize::MAX);
        }
        if let Some(bytes) = snap.charged_bytes {
            output.push_counter(node, "allocx-cache::charged_bytes", bytes, false);
            output.push_counter(node, "allocx-cache::credit_bytes", snap.credit_bytes, false);
        }
        Some(node)
    }
}

#[cfg(test)]
#[test]
fn saturated_thread_cache_counters_are_reported_and_aggregated() {
    let metrics = Counters::<1>::new();
    metrics.hits.store(usize::MAX, Ordering::Relaxed);
    metrics.hit();
    let ledger = Ledger::new(None, || AtomicUsize::new(0));
    let snap = metrics.snapshot(&ledger);
    assert_eq!(snap.hits, usize::MAX);
    assert!(snap.saturated);
    let mut nodes = [None; 1];
    let mut counters = [None; 16];
    let mut output = InspectOutput::new(&mut nodes, &mut counters).expect("empty output");
    metrics
        .inspect(&metrics.snapshot(&ledger), &mut output, None)
        .expect("node");
    assert!(
        output.nodes()[0]
            .as_ref()
            .is_some_and(|node| node.stats().counters_saturated())
    );
    let find = |name| {
        output
            .counters()
            .iter()
            .flatten()
            .find(|counter| counter.name() == name)
    };
    assert!(
        find("allocx-cache::hits")
            .is_some_and(|counter| counter.saturated() && counter.value() == usize::MAX)
    );
    assert!(
        find("allocx-cache::misses")
            .is_some_and(|counter| !counter.saturated() && counter.value() == 0)
    );
}
