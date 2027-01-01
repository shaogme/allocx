use allocx_core::{
    BudgetPort, InspectNodeIndex, InspectOutput, Vm,
    diagnostics::{
        Cost, Coverage,
        Reading::{Bounds, Exact, Unavailable},
        Reason,
        Window::Node,
    },
};

use super::VmSource;
use crate::diag::{
    BOUNDS, COMMITS, DECOMMITS, FAILURES, ISOLATED, LONGEST, PEAK_FREE, PEAK_Q, REPAIRED, REPAIRS,
    WIDTHS,
};

#[cfg(feature = "diagnostics")]
use allocx_core::diagnostics::Reading::Saturated;
#[cfg(feature = "diagnostics")]
use core::array::from_fn;

pub(super) struct Observation<'source, 'meta, P: BudgetPort<Vm>> {
    source: &'source VmSource<'meta, P>,
}

impl<'source, 'meta, P: BudgetPort<Vm>> Observation<'source, 'meta, P> {
    pub(super) fn new(source: &'source VmSource<'meta, P>) -> Self {
        Self { source }
    }

    pub(super) fn export(&self, out: &mut InspectOutput<'_>, node: InspectNodeIndex) {
        let bounds = self.source.commit_bounds();
        out.record(
            node,
            &BOUNDS,
            Bounds {
                low: bounds.known_active_bytes(),
                high: bounds.committed_upper_bytes(),
            },
            Node,
        );
        if out.requested(&LONGEST, false) {
            if !self.source.mapping.live() {
                out.record(node, &LONGEST, Unavailable(Reason::InvalidState), Node);
            } else {
                let default = [self.source.page_size];
                let alignments = if out.alignments().is_empty() {
                    &default[..]
                } else {
                    out.alignments()
                };
                let mut rows = [(None, Exact(0)); 8];
                let mut missing = 0usize;
                for (i, &alignment) in alignments.iter().enumerate() {
                    let step = (alignment / self.source.page_size).max(1);
                    let value = self.source.pages.indexed_longest(step).map_or_else(
                        || {
                            missing += 1;
                            Unavailable(Reason::ScanDenied)
                        },
                        Exact,
                    );
                    rows[i] = (Some(alignment), value);
                }
                let cost = if missing == 0 {
                    Cost::Cheap
                } else {
                    missing
                        .checked_mul(self.source.pages.len())
                        .map_or(Cost::Unbounded, Cost::Scan)
                };
                let rows = &mut rows[..alignments.len()];
                if let Some(batch) = out.prepare(node, &LONGEST, rows.len(), cost) {
                    rows.sort_unstable_by_key(|r| r.0);
                    for (alignment, value) in rows.iter_mut() {
                        if matches!(value, Unavailable(_)) {
                            *value = Exact(self.source.pages.longest_run(
                                (alignment.unwrap_or(1) / self.source.page_size).max(1),
                            ));
                        }
                    }
                    batch.write(rows, Node, Coverage::Whole);
                }
            }
        }
        let fields = [
            &COMMITS, &DECOMMITS, &REPAIRS, &FAILURES, &ISOLATED, &REPAIRED, &PEAK_FREE, &PEAK_Q,
        ];
        #[cfg(feature = "diagnostics")]
        {
            let a = self.source.activity();
            let vals = [
                a.commits,
                a.decommits,
                a.repairs,
                a.failures,
                a.isolated,
                a.repaired,
                a.peak_free,
                a.peak_quarantined,
            ];
            for (i, (def, v)) in fields.into_iter().zip(vals).enumerate() {
                out.record(
                    node,
                    def,
                    if i < 6 && self.source.activity.exceeded(i) {
                        Saturated
                    } else {
                        Exact(v)
                    },
                    Node,
                );
            }
            if let Some(batch) = out.prepare(node, &WIDTHS, 4, Cost::Cheap) {
                let rows: [_; 4] = from_fn(|i| {
                    (
                        Some(i),
                        if self.source.activity.exceeded(6 + i) {
                            Saturated
                        } else {
                            Exact(a.widths[i])
                        },
                    )
                });
                batch.write(&rows, Node, Coverage::Whole);
            }
        }
        #[cfg(not(feature = "diagnostics"))]
        for def in fields.into_iter().chain([&WIDTHS]) {
            out.record(node, def, Unavailable(Reason::Disabled), Node);
        }
    }
}
