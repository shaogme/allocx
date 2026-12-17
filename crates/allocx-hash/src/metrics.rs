//! Hash component descriptors and explicit query batches.
//! Backend code 0 = Swiss, 1 = Chained. Histogram ranges are 0, 1,
//! 2, 3–4, 5–8, 9–16, 17–32, 33–64, 65+. Coverage describes the
//! batch, not every lookup in the table's lifetime.
use crate::{Swiss, backend::Probe};
use allocx_core::{
    Inspect, InspectNodeIndex, InspectOutput, diagnostic_metrics,
    diagnostics::{
        Cost, Coverage,
        Reading::{self, Exact, Saturated, Unavailable},
        Reason,
        Window::{Batch, Node},
    },
};
use core::marker::PhantomData;

#[cfg(feature = "diagnostic-events")]
use allocx_core::EventCount;

#[cfg(feature = "tpht-chained")]
use crate::{backend::Geometry, tpht::Chains};

diagnostic_metrics! {"allocx-hash";
    BACKEND:"backend",Category,Code,Scalar,Current;
    LEN:"len",Gauge,Entries,Scalar,Current;
    SLOTS:"slots",Gauge,Slots,Scalar,Current;
    CAPACITY:"capacity",Gauge,Entries,Scalar,Current;
    BACKING:"backing_request_bytes",Gauge,Bytes,Scalar,Current;
    DELETED:"deleted",Gauge,Slots,Scalar,Current;
    HEADS:"heads",Gauge,Entries,Scalar,Current;
    SPILLS:"spills",Gauge,Entries,Scalar,Current;
    PLACEMENTS:"spill_placements",Counter,Events,Scalar,SinceRebuildOrClear;
    MARKED:"marked_heads",Gauge,Entries,Scalar,Current;
    LONGEST:"longest_chain",Gauge,Entries,Scalar,Current;
    PLAN_PEAK:"rehash_plan_peak_bytes",Peak,Bytes,Scalar,SinceInit;
    HELD_PEAK:"rehash_held_peak_bytes",Peak,Bytes,Scalar,SinceInit;
    COMPLETED:"rehash_completed",Counter,Events,Scalar,SinceInit;
    ELIGIBLE:"eligible",Counter,Queries,Scalar,Batch;
    SAMPLED:"sampled",Counter,Queries,Scalar,Batch;
    STRIDE:"sample_every",Gauge,Queries,Scalar,Batch;
    HIT_GROUPS:"probe_hit_groups",Bucket,Queries,Bin,Batch;
    MISS_GROUPS:"probe_miss_groups",Bucket,Queries,Bin,Batch;
    HIT_SCAN:"probe_hit_scan_slots",Bucket,Queries,Bin,Batch;
    MISS_SCAN:"probe_miss_scan_slots",Bucket,Queries,Bin,Batch;
    HIT_CMP:"probe_hit_comparisons",Bucket,Queries,Bin,Batch;
    MISS_CMP:"probe_miss_comparisons",Bucket,Queries,Bin,Batch;
}

// A snapshot of the ordinary table metrics. Only Swiss tracks deletions;
// a Chained table reports spill metadata separately under its own descriptors.
pub(crate) struct TableUsage {
    pub(crate) len: usize,
    pub(crate) capacity: usize,
    pub(crate) slots: usize,
    pub(crate) backing: usize,
    pub(crate) deleted: Option<usize>,
    #[cfg(feature = "diagnostic-events")]
    pub(crate) events: [EventCount; 3],
}

pub(crate) struct TableReport;

impl TableReport {
    pub(crate) fn record(out: &mut InspectOutput<'_>, node: InspectNodeIndex, usage: TableUsage) {
        for (def, val) in [
            (&BACKEND, Exact(usage.deleted.is_none() as usize)),
            (&LEN, Exact(usage.len)),
            (&SLOTS, Exact(usage.slots)),
            (&CAPACITY, Exact(usage.capacity)),
            (&BACKING, Exact(usage.backing)),
            (
                &DELETED,
                usage
                    .deleted
                    .map_or(Unavailable(Reason::NotApplicable), Exact),
            ),
        ] {
            out.record(node, def, val, Node);
        }
        #[cfg(feature = "diagnostic-events")]
        let ev = usage.events.map(Into::into);
        #[cfg(not(feature = "diagnostic-events"))]
        let ev = [Unavailable(Reason::Disabled); 3];
        for (def, v) in [&PLAN_PEAK, &HELD_PEAK, &COMPLETED].into_iter().zip(ev) {
            out.record(node, def, v, Node);
        }
    }

    #[cfg(feature = "tpht-chained")]
    pub(crate) fn record_chains(
        out: &mut InspectOutput<'_>,
        node: InspectNodeIndex,
        metadata: &[u8],
        g: Geometry,
        spill_counts: (usize, Option<usize>),
    ) {
        let (spills, placements) = spill_counts;
        out.record(node, &HEADS, Exact(g.heads()), Node);
        out.record(node, &SPILLS, Exact(spills), Node);
        let count = match placements {
            Some(usize::MAX) => Reading::LowerBound(usize::MAX),
            Some(v) => Exact(v),
            None => Unavailable(Reason::Disabled),
        };
        out.record(node, &PLACEMENTS, count, Node);
        // Reserve space and pay for the traversal first. Both values come from
        // one walk, even when only the second metric was admitted.
        let mut pair = None;
        for def in [&MARKED, &LONGEST] {
            let cost = if pair.is_some() {
                Cost::Scan(0)
            } else {
                g.heads()
                    .checked_add(g.slots())
                    .map_or(Cost::Unbounded, Cost::Scan)
            };
            if let Some(batch) = out.prepare(node, def, 1, cost) {
                let (marks, longest) = *pair.get_or_insert_with(|| {
                    if g.heads() == 0 {
                        (0, 0)
                    } else {
                        Chains::lengths(metadata, g)
                    }
                });
                batch.scalar(Exact(if def == &MARKED { marks } else { longest }), Node);
            }
        }
    }
}

/// One backend and container kind per batch. Sampling advances only after
/// normal returns; periodic selection can correlate with the input stream.
/// The const argument is `false` for Map, `true` for Set. Capture the table
/// and query batch as distinct roots, even when every lookup is observed.
///
/// ```
/// use allocx_core::{InspectOutput, Release, diagnostics::DiagnosticRequest};
/// use allocx_hash::{HashMap, LookupSamples, Swiss};
/// use core::hash::BuildHasher;
///
/// fn observe<A: Release, S: BuildHasher>(map: &HashMap<u64, u64, A, S, Swiss>) {
///     let mut sample = LookupSamples::new(2).unwrap();
///     for key in [1, 2, 3, 4] {
///         let _ = map.get_observed(&key, &mut sample);
///     }
///     let mut nodes = [None; 2];
///     let mut details = [None; 56];
///     let mut out = InspectOutput::with_diagnostics(&mut nodes, &mut [], &mut details,
///         DiagnosticRequest::cheap()).unwrap();
///     out.capture(map);
///     assert_eq!(out.capture(&sample).nodes_written(), 2);
///     assert!(!out.diagnostic_report().unwrap().truncated);
/// }
/// ```
pub struct LookupSamples<B = Swiss, const SET: bool = false> {
    backend: PhantomData<B>,
    chained: Option<bool>,
    every: usize,
    left: usize,
    total: usize,
    taken: usize,
    overflow: bool,
    bins: [[usize; 9]; 4],
}

impl<B, const SET: bool> LookupSamples<B, SET> {
    /// Starts an empty batch selecting every `every`-th normally returned
    /// observed lookup. A zero interval is invalid. Ordinary lookups are
    /// never counted unless submitted through an observed lookup API.
    pub fn new(every: usize) -> Option<Self> {
        if every == 0 {
            return None;
        }
        Some(Self {
            backend: PhantomData,
            chained: None,
            every,
            left: every,
            total: 0,
            taken: 0,
            overflow: false,
            bins: [[0; 9]; 4],
        })
    }

    pub(crate) fn due(&self) -> bool {
        self.left == 1
    }

    pub(crate) fn finish(&mut self, hit: bool, work: Probe, chained: bool) {
        self.chained = Some(chained);
        self.overflow |= self.total == usize::MAX;
        self.total = self.total.saturating_add(1);
        self.left -= 1;
        if self.left != 0 {
            return;
        }
        self.left = self.every;
        self.taken = self.taken.saturating_add(1);
        for (group, n) in [
            if chained {
                work.spill_scan
            } else {
                work.groups
            },
            work.comparisons,
        ]
        .into_iter()
        .enumerate()
        {
            let bin = match n {
                0 => 0,
                1 => 1,
                2 => 2,
                3..=4 => 3,
                5..=8 => 4,
                9..=16 => 5,
                17..=32 => 6,
                33..=64 => 7,
                _ => 8,
            };
            let v = &mut self.bins[2 * group + usize::from(!hit)][bin];
            *v = v.saturating_add(1);
        }
    }
}

impl<B, const SET: bool> Inspect for LookupSamples<B, SET> {
    fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let Some(node) = out.push_node(
            if SET {
                "allocx-hash::SetSamples"
            } else {
                "allocx-hash::MapSamples"
            },
            None,
            parent,
            Default::default(),
        ) else {
            return;
        };
        let read = |v| {
            if self.overflow && v == usize::MAX {
                Reading::LowerBound(v)
            } else {
                Exact(v)
            }
        };
        out.record(
            node,
            &BACKEND,
            self.chained
                .map_or(Unavailable(Reason::NoSamples), |v| Exact(v as usize)),
            Batch,
        );
        out.record(node, &STRIDE, Exact(self.every), Batch);
        out.record(
            node,
            &ELIGIBLE,
            if self.overflow {
                Saturated
            } else {
                Exact(self.total)
            },
            Batch,
        );
        out.record(node, &SAMPLED, read(self.taken), Batch);
        let Some(chained) = self.chained else { return };
        let axes = if chained {
            [&HIT_SCAN, &MISS_SCAN]
        } else {
            [&HIT_GROUPS, &MISS_GROUPS]
        };
        for (def, bins) in axes
            .into_iter()
            .chain([&HIT_CMP, &MISS_CMP])
            .zip(self.bins.iter())
        {
            if self.taken == 0 || self.overflow {
                out.record(
                    node,
                    def,
                    Unavailable(if self.overflow {
                        Reason::SaturationUnknown
                    } else {
                        Reason::NoSamples
                    }),
                    Batch,
                );
            } else if let Some(w) = out.prepare(node, def, 9, Cost::Cheap) {
                w.counts(
                    0,
                    bins,
                    Batch,
                    Coverage::Sample {
                        taken: self.taken,
                        eligible: Some(self.total),
                        method: "periodic completed lookups",
                    },
                );
            }
        }
    }
}
