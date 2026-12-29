//! Same live weights and edges, different historical spans. No graph mutation in either arm.
use std::{
    hint::black_box,
    io::{Error, Result},
};

use allocx_bench::{
    BenchConfig, Comparison, Datum, HostSystem, Observation, Output, Stage, Workload,
};
use allocx_graph::{
    DefaultTag, DfsScratch, DfsWorkspace, DiGraph, Directed, NodeId, ReservePolicy, ScratchStats,
    SparseDfsScratch, VisitSet,
};

type Table = DiGraph<u64, (), HostSystem, HostSystem>;

pub struct VisitSets;

struct Geometry {
    id: &'static str,
    ratio: usize,
    few: bool,
}

impl Geometry {
    const fn new(id: &'static str, ratio: usize, few: bool) -> Self {
        Self { id, ratio, few }
    }
}

struct Trace {
    graph: Table,
    source: NodeId,
    expected: Datum,
}

impl Trace {
    fn new(live: usize, stride: usize, seed: u64, few: bool) -> Result<Self> {
        let mut graph = Table::with_allocators(HostSystem, HostSystem);
        let span = live * stride;
        graph
            .try_reserve_nodes_with(span, ReservePolicy::exact())
            .map_err(Error::other)?;
        let mut issued = Vec::with_capacity(span);
        for slot in 0..span {
            issued.push(
                graph
                    .try_add_node((slot / stride) as u64 ^ seed)
                    .map_err(|e| Error::other(e.error()))?,
            );
        }
        let mut kept = Vec::with_capacity(live);
        for (slot, id) in issued.into_iter().enumerate() {
            if slot.is_multiple_of(stride) {
                kept.push(id);
            } else {
                graph.take_isolated_node(id).map_err(Error::other)?;
            }
        }
        let reachable = if few { 4 } else { live };
        for pair in kept[..reachable].windows(2) {
            graph.try_link(pair[0], pair[1], ()).map_err(Error::other)?;
        }
        if graph.node_storage().issued_slots != span || graph.node_count() != live {
            return Err(Error::other(
                "fixture did not preserve the requested slot span/live ratio",
            ));
        }
        Ok(Self {
            graph,
            source: kept[0],
            expected: Datum {
                units_per_iter: reachable as u64,
                digest: (0..reachable).map(|i| i as u64 ^ seed).sum(),
            },
        })
    }

    fn walk<S: VisitSet<DefaultTag>>(
        &self,
        scratch: &mut DfsWorkspace<S, HostSystem, DefaultTag, Directed>,
        rounds: usize,
    ) -> Result<Datum> {
        let mut result = Datum {
            units_per_iter: 0,
            digest: 0,
        };
        for _ in 0..rounds {
            let graph = black_box(&self.graph);
            let walk = graph
                .try_dfs(black_box(self.source), scratch)
                .map_err(Error::other)?;
            let mut count = 0;
            let mut digest = 0_u64;
            for key in walk {
                count += 1;
                digest = digest.wrapping_add(
                    *graph
                        .node(key)
                        .ok_or_else(|| Error::other("discovered an invalid key"))?,
                );
            }
            result = black_box(Datum {
                units_per_iter: count,
                digest,
            });
        }
        Ok(result)
    }
}

fn record(output: &mut Output, work: &Workload<'_>, side: &str, stats: ScratchStats) -> Result<()> {
    for (key, value) in [
        ("visited-request", stats.visited_requested_bytes),
        ("visited-grant", stats.visited_granted_bytes),
        ("frontier-request", stats.frontier_requested_bytes),
        ("frontier-grant", stats.frontier_granted_bytes),
    ] {
        output.observation(
            work,
            side,
            Observation {
                stage: "post-walk",
                key,
                index: 0,
                value: Some(value as u128),
                unit: "byte",
                quality: "exact",
                reason: "",
            },
        )?;
    }
    Ok(())
}

impl VisitSets {
    pub fn run(config: &BenchConfig, output: &mut Output) -> Result<()> {
        let input = config.inputs();
        let live = match (input.size.as_str(), input.items) {
            ("smoke", None) => 16,
            ("small", None) => 128,
            _ => return Err(Error::other("visit-sets uses fixed smoke/small geometries")),
        };
        for &seed in &input.seeds {
            for Geometry { id, ratio, few } in [
                Geometry::new("graph.visits.1", 1, false),
                Geometry::new("graph.visits.8", 8, false),
                Geometry::new("graph.visits.64", 64, false),
                Geometry::new("graph.visits.1024", 1024, false),
                Geometry::new("graph.visits.few-1024", 1024, true),
            ] {
                let t = Trace::new(live, ratio, seed, few)?;
                let mut dense = DfsScratch::with_allocators(HostSystem, HostSystem);
                let mut sparse = SparseDfsScratch::with_allocators(HostSystem, HostSystem);
                // Pay initial issuance before timing; each timed walk pays its own reset/index build.
                let reference = t.walk(&mut dense, 1)?;
                let candidate = t.walk(&mut sparse, 1)?;
                if reference.digest != t.expected.digest
                    || reference.units_per_iter != t.expected.units_per_iter
                    || candidate.digest != t.expected.digest
                    || candidate.units_per_iter != t.expected.units_per_iter
                {
                    return Err(Error::other(
                        "visitation differs from independent reachability oracle",
                    ));
                }
                for lane in [Stage::Timing, Stage::Space] {
                    let work = Workload {
                        id,
                        lane,
                        seed,
                        items: live as u64,
                        unit: "live-node-visited",
                        setup: "frozen fragmented chain; dense/sorted-sparse DFS; includes preparing scratch",
                        allocator: "HostSystem for explicit endpoints; exact observation of each scratch ticket",
                        trace_digest: seed
                            ^ ((ratio as u64) << 32)
                            ^ (live as u64)
                            ^ ((few as u64) << 62),
                        expected: t.expected,
                        comparison: Comparison::Paired("dense-bitmap"),
                    };
                    match input.stage {
                        Stage::Plan => output.plan(config, &work)?,
                        Stage::Verify => output.check(&work, candidate)?,
                        Stage::Timing if lane == Stage::Timing => output.execute(
                            config,
                            &work,
                            |n| t.walk(&mut dense, n),
                            |n| t.walk(&mut sparse, n),
                        )?,
                        Stage::Space if lane == Stage::Space => {
                            record(output, &work, "dense", dense.storage())?;
                            record(output, &work, "sparse", sparse.storage())?;
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(())
    }
}
