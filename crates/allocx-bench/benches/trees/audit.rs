//! Space, structure, and refusal checks are never run by the timing binary.

use std::{
    hint::black_box,
    io::{Error, Result},
};

use allocx_bench::{BenchConfig, Comparison, Failure, Observation, Output, Stage, Workload};

use super::{
    backend::Tree,
    meter::Session,
    trace::{Trace, Word},
};

struct Series<'a> {
    output: &'a mut Output,
    spec: &'a Workload<'a>,
    side: &'a str,
}

impl Series<'_> {
    fn record(&mut self, stage: &str, key: &str, value: usize, unit: &str) -> Result<()> {
        self.output.observation(
            self.spec,
            self.side,
            Observation {
                stage,
                key,
                index: 0,
                value: Some(value as u128),
                unit,
                quality: "exact",
                reason: "",
            },
        )
    }
}

pub(super) struct Audit<'a, K, V>(&'a Trace<K, V>);

impl<K: Word, V: Word> Audit<'_, K, V> {
    fn space<T: Tree<K, V>>(
        &self,
        output: &mut Output,
        spec: &Workload<'_>,
        side: &str,
        minimum: u64,
    ) -> Result<()> {
        let session = Session::start();
        let mut tree = T::empty();
        if self.0.fill(&mut tree) != spec.items {
            return Err(Error::other("unexpected duplicate in build"));
        }
        black_box(&tree);
        let live = session.snapshot();
        drop(tree);
        let after = session.snapshot();
        session.close()?;
        if live.bytes == 0 || (live.bytes as u64) < minimum {
            return Err(Error::other(
                "live allocation below declared working-set floor",
            ));
        }
        let mut series = Series { output, spec, side };
        series.record("built", "live_bytes", live.bytes, "byte")?;
        series.record("built", "live_blocks", live.blocks, "block")?;
        series.record("built", "peak_bytes", live.peak, "byte")?;
        series.record("built", "allocations", live.allocations, "call")?;
        series.record("drop", "live_bytes", after.bytes, "byte")?;
        series.record("drop", "live_blocks", after.blocks, "block")?;
        Ok(())
    }

    fn structure<T: Tree<K, V>>(&self, output: &mut Output, spec: &Workload<'_>) -> Result<()> {
        let mut tree = T::empty();
        if self.0.fill(&mut tree) != spec.items {
            return Err(Error::other("unexpected duplicate in build"));
        }
        let shape = tree
            .shape()
            .ok_or_else(|| Error::other("no structure provider"))?;
        if shape.entries as u64 != spec.items
            || shape.node_count != shape.internal_count + shape.leaf_count
            || shape.internal_child_count + 1 != shape.node_count
        {
            return Err(Error::other("inconsistent tree structure"));
        }
        let mut series = Series {
            output,
            spec,
            side: "candidate",
        };
        series.record("built", "nodes", shape.node_count, "node")?;
        series.record("built", "leaves", shape.leaf_count, "node")?;
        series.record("built", "height", shape.height, "edge")?;
        series.record("built", "entries", shape.entries, "entry")?;
        series.record("built", "min_leaf_entries", shape.min_leaf_entries, "entry")?;
        series.record("built", "max_leaf_entries", shape.max_leaf_entries, "entry")?;
        series.record("built", "leaf_capacity", shape.leaf_capacity, "entry")?;
        series.record(
            "built",
            "internal_child_count",
            shape.internal_child_count,
            "edge",
        )?;
        series.record(
            "built",
            "internal_child_capacity",
            shape.internal_child_capacity,
            "edge",
        )?;
        Ok(())
    }

    fn refusal<T: Tree<K, V>>(
        &self,
        output: &mut Output,
        spec: &Workload<'_>,
        first: bool,
    ) -> Result<()> {
        let session = Session::start();
        let mut tree = T::empty();
        let start = usize::from(!first);
        if !first {
            let (key, value) = self.0.entries()[0];
            if tree.insert_one(key, value) != Ok(None) {
                return Err(Error::other("initial allocation failed before injection"));
            }
        }
        session.reject();
        for (step, &(k, v)) in self.0.entries().iter().enumerate().skip(start) {
            let before = session.snapshot();
            let Err(returned) = tree.insert_one(k, v) else {
                continue;
            };
            let after = session.snapshot();
            // Check input identity, not just the count, and the whole successful
            // prefix. This scratch vector is created after both observations.
            let mut prefix = self.0.entries()[..step].to_vec();
            prefix.sort_unstable();
            let intact = returned == (k, v) && tree.len() == step && tree.ordered().eq(prefix);
            let injected = session.denied();
            drop(tree);
            session.close()?;
            if !injected || !intact || before.bytes != after.bytes || before.blocks != after.blocks
            {
                return Err(Error::other("tree refusal was not allocation-atomic"));
            }
            return output.failure(
                spec,
                Failure {
                    step: step as u64 + 1,
                    cause: if first {
                        "empty-allocation"
                    } else {
                        "first-growth"
                    },
                    expected: true,
                    completed: step as u64,
                    returned: 1,
                    live_before: before.bytes as u64,
                    live_after: after.bytes as u64,
                    digest: spec.expected.digest,
                },
            );
        }
        Err(Error::other(
            "refusal trace did not reach a node allocation",
        ))
    }

    pub(super) fn profile<A: Tree<K, V>, X: Tree<K, V>>(
        config: &BenchConfig,
        output: &mut Output,
        trace: &Trace<K, V>,
        mut spec: Workload<'_>,
    ) -> Result<()> {
        let audit = Audit(trace);
        let input = config.inputs();
        let minimum = if input.size == "full" {
            input
                .llc_bytes
                .and_then(|n| n.checked_mul(4))
                .ok_or_else(|| Error::other("invalid LLC"))?
        } else {
            0
        };
        for lane in [Stage::Space, Stage::Structure, Stage::Failure] {
            spec.lane = lane;
            if lane != Stage::Space {
                spec.comparison = Comparison::Absolute;
            }
            match input.stage {
                Stage::Plan => output.plan(config, &spec)?,
                Stage::Verify => output.check(&spec, trace.check::<X>()?)?,
                stage if stage == lane => match lane {
                    Stage::Space => {
                        audit.space::<A>(output, &spec, "reference", minimum)?;
                        audit.space::<X>(output, &spec, "candidate", minimum)?;
                    }
                    Stage::Structure => audit.structure::<X>(output, &spec)?,
                    Stage::Failure => {
                        audit.refusal::<X>(output, &spec, true)?;
                        audit.refusal::<X>(output, &spec, false)?;
                    }
                    _ => return Err(Error::other("invalid audit lane")),
                },
                _ => {}
            }
        }
        Ok(())
    }
}
