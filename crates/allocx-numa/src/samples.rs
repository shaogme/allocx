#[cfg(feature = "inspect-ext")]
use allocx_core::{Inspect, InspectNodeIndex, InspectOutput};
#[cfg(feature = "inspect-ext")]
use allocx_vm::VmPlacementQueryError;

/// One explicitly queried physical page node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlacementObservation {
    /// NUMA node reported by the operating system at query time.
    pub node_id: usize,
}

#[cfg(feature = "inspect-ext")]
mod metric_defs {
    use allocx_core::diagnostic_metrics;

    diagnostic_metrics! {"allocx-numa";
        POLICY:"requested_policy",Category,Code,Scalar,Current;
        RESULT:"placement_result",Category,Code,Scalar,Current;
        REASON:"degradation_reason",Category,Code,Scalar,Current;
        DEGRADED:"degraded_acquisitions",Counter,Calls,Scalar,SinceInit;
        HITS:"node_hits",Bucket,Observations,NodeId,Batch;
        OTHER:"other_nodes",Counter,Observations,Scalar,Batch;
        UNSUPPORTED:"unsupported",Counter,Observations,Scalar,Batch;
        UNAVAILABLE:"unavailable",Counter,Observations,Scalar,Batch;
        ERRORS:"other_errors",Counter,Observations,Scalar,Batch;
        ATTEMPTED:"attempted",Counter,Observations,Scalar,Batch;
    }
}

#[cfg(feature = "inspect-ext")]
/// Requested policy and realized configuration, separate from explicit
/// placement observations. Policy codes 0–4 denote default, local-at-fault,
/// preferred, bind, and interleave. Configuration result 0 is accepted, 1 is
/// degraded; reason codes 1 and 2 mean unsupported and backend rejection.
/// Observation buckets include repeated observations, not unique pages.
pub mod diag {
    pub use super::metric_defs::{
        ATTEMPTED, DEGRADED, ERRORS, HITS, OTHER, POLICY, REASON, RESULT, UNAVAILABLE, UNSUPPORTED,
    };
}
/// Fixed observation batch, never stores addresses or makes OS calls.
/// Caller supplies strictly increasing node IDs (at most 32). Counted
/// observations need not correspond to distinct pages.
#[cfg(feature = "inspect-ext")]
pub struct PlacementSamples<const N: usize> {
    ids: [usize; N],
    counts: [usize; N],
    rest: [usize; 4],
    attempted: usize,
    limit: usize,
}

#[cfg(feature = "inspect-ext")]
impl<const N: usize> PlacementSamples<N> {
    /// Starts an empty batch of at most `limit` submitted results. Rejects
    /// more than 32 node IDs or IDs that are not strictly increasing.
    /// Successful observations at unlisted nodes contribute to the other bucket.
    pub fn new(ids: [usize; N], limit: usize) -> Option<Self> {
        if N > 32 || ids.windows(2).any(|p| p[0] >= p[1]) {
            return None;
        }
        Some(Self {
            ids,
            counts: [0; N],
            rest: [0; 4],
            attempted: 0,
            limit,
        })
    }

    /// Number of additional results this batch accepts, including errors.
    pub fn remaining(&self) -> usize {
        self.limit - self.attempted
    }

    /// Records one explicitly obtained result, including a failed query.
    /// Returns false without changing the batch if its limit is exhausted.
    pub fn record(&mut self, result: Result<PlacementObservation, VmPlacementQueryError>) -> bool {
        if self.remaining() == 0 {
            return false;
        }
        self.attempted += 1;
        match result {
            Ok(v) => {
                if let Ok(i) = self.ids.binary_search(&v.node_id) {
                    self.counts[i] += 1
                } else {
                    self.rest[0] += 1
                }
            }
            Err(VmPlacementQueryError::Unsupported) => self.rest[1] += 1,
            Err(VmPlacementQueryError::Unavailable) => self.rest[2] += 1,
            Err(_) => self.rest[3] += 1,
        }
        true
    }
}

#[cfg(feature = "inspect-ext")]
impl<const N: usize> Inspect for PlacementSamples<N> {
    fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        use allocx_core::diagnostics::{Cost, Coverage, Reading::Exact, Window::Batch};
        use diag::{ATTEMPTED, ERRORS, HITS, OTHER, UNAVAILABLE, UNSUPPORTED};
        let Some(node) = out.push_node(
            "allocx-numa::PlacementSamples",
            None,
            parent,
            Default::default(),
        ) else {
            return;
        };
        let cover = Coverage::Sample {
            taken: self.attempted,
            eligible: None,
            method: "caller observations; repeats counted",
        };
        out.record(node, &ATTEMPTED, Exact(self.attempted), Batch);
        for (def, value) in [&OTHER, &UNSUPPORTED, &UNAVAILABLE, &ERRORS]
            .into_iter()
            .zip(self.rest)
        {
            if let Some(b) = out.prepare(node, def, 1, Cost::Cheap) {
                b.write(&[(None, Exact(value))], Batch, cover);
            }
        }
        if N != 0
            && let Some(b) = out.prepare(node, &HITS, N, Cost::Cheap)
        {
            let mut rows = [(None, Exact(0)); 32];
            for (i, row) in rows.iter_mut().take(N).enumerate() {
                *row = (Some(self.ids[i]), Exact(self.counts[i]));
            }
            b.write(&rows[..N], Batch, cover);
        }
    }
}
