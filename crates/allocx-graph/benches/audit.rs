use std::io::{Error, Result};

use allocx_bench::{
    BenchConfig, Comparison, Datum, Failure, HostSystem, Observation, Output, Stage, Workload,
};
use allocx_core::AllocError;
use allocx_graph::{DiGraph, LinkErrorKind, ReservePolicy, StorageStats};
use allocx_testkit::{GrantFault, GrantRecorder};

use super::fixture::Weight;

#[derive(Clone, Copy)]
enum Kind {
    Empty,
    One,
    SparseWide,
    Reject,
}

struct Record {
    nodes: StorageStats,
    edges: StorageStats,
    renewals: usize,
    digest: u64,
}

const CASES: [Kind; 4] = [Kind::Empty, Kind::One, Kind::SparseWide, Kind::Reject];

impl Kind {
    const fn id(self) -> &'static str {
        match self {
            Self::Empty => "graph.layout.empty",
            Self::One => "graph.layout.one",
            Self::SparseWide => "graph.layout.sparse-wide",
            Self::Reject => "graph.failure.edge-renewal",
        }
    }

    const fn amount(self) -> usize {
        match self {
            Self::Empty => 0,
            Self::One | Self::Reject => 1,
            Self::SparseWide => 128,
        }
    }

    const fn lane(self) -> Stage {
        match self {
            Self::Reject => Stage::Failure,
            _ => Stage::Space,
        }
    }
}

fn observe<const WORDS: usize>(kind: Kind, seed: u64) -> Result<Record> {
    let nodes = GrantRecorder::<_, 1>::new(HostSystem);
    let edges = GrantRecorder::<_, 1>::new(HostSystem);
    let mut graph = DiGraph::<u64, Weight<WORDS>, _, _>::with_allocators(&nodes, &edges);
    let n = kind.amount();
    graph
        .try_reserve_nodes_with((n > 0) as usize, ReservePolicy::exact())
        .map_err(Error::other)?;
    graph
        .try_reserve_edges_with(n, ReservePolicy::exact())
        .map_err(Error::other)?;
    if n != 0 {
        let node = graph
            .try_add_node(seed)
            .map_err(|e| Error::other(e.error()))?;
        for _ in 0..n {
            let edge = graph
                .try_link(node, node, Weight::seeded(seed))
                .map_err(|e| Error::other(format!("{:?}", e.kind())))?;
            if graph.edge(edge).is_none() {
                return Err(Error::other("missing edge during fill"));
            }
        }
        if matches!(kind, Kind::SparseWide) {
            let old: Vec<_> = graph.edges().map(|e| e.id()).take(n - 1).collect();
            for edge in old {
                let _ = graph
                    .unlink(edge)
                    .ok_or_else(|| Error::other("missing old edge"))?;
            }
        }
        if matches!(kind, Kind::Reject) {
            let before = graph.edge_storage();
            edges.inject(GrantFault::Refuse(AllocError::exhausted()));
            let Err(error) = graph.try_link(node, node, Weight::seeded(seed.wrapping_add(1)))
            else {
                return Err(Error::other("failure injection did not reach renewal"));
            };
            if error.kind() != LinkErrorKind::Reserve(AllocError::exhausted().into())
                || error.into_value().digest()
                    != Weight::<WORDS>::seeded(seed.wrapping_add(1)).digest()
                || graph.edge_storage() != before
                || graph.incident_edges(node).map(Iterator::count) != Some(1)
            {
                return Err(Error::other(
                    "refused edge changed the graph, grant or weight",
                ));
            }
        }
    }
    let digest = graph
        .edges()
        .map(|e| e.weight().digest())
        .fold(0_u64, u64::wrapping_add);
    let result = Record {
        nodes: graph.node_storage(),
        edges: graph.edge_storage(),
        renewals: edges.resizes(),
        digest,
    };
    drop(graph);
    if [
        nodes.live(),
        nodes.mismatches(),
        edges.live(),
        edges.mismatches(),
    ] != [0; 4]
    {
        return Err(Error::other("a table failed to retire its exact ticket"));
    }
    Ok(result)
}

fn record_table(
    output: &mut Output,
    work: &Workload<'_>,
    index: u64,
    stats: StorageStats,
) -> Result<()> {
    for (key, (value, unit)) in [
        ("requested", (stats.requested_bytes, "byte")),
        ("authorized", (stats.granted_bytes, "byte")),
        ("live", (stats.live, "slot")),
        ("issued_slots", (stats.issued_slots, "slot")),
        ("usable_slots", (stats.usable_slots, "slot")),
        ("headroom", (stats.insertion_headroom, "slot")),
    ] {
        output.observation(
            work,
            "candidate",
            Observation {
                stage: if index == 0 { "nodes" } else { "edges" },
                key,
                index,
                value: Some(value as u128),
                unit,
                quality: "exact",
                reason: "",
            },
        )?;
    }
    Ok(())
}

pub struct Audit;

impl Audit {
    pub fn run(config: &BenchConfig, output: &mut Output) -> Result<()> {
        let input = config.inputs();
        if input.size == "full" || input.items.is_some() {
            return Err(Error::other("graph audit uses fixed geometries"));
        }
        for &seed in &input.seeds {
            for kind in CASES {
                let digest = if kind.amount() == 0 {
                    0
                } else {
                    Weight::<1>::seeded(seed).digest()
                };
                let expected = Datum {
                    units_per_iter: 1,
                    digest,
                };
                let work = Workload {
                    id: kind.id(),
                    lane: kind.lane(),
                    seed,
                    items: kind.amount() as u64,
                    unit: "graph",
                    setup: "separate node and edge tickets; sparse case keeps 1/128 large edges",
                    allocator: "independent exact-recording System endpoints",
                    trace_digest: seed ^ kind.amount() as u64,
                    expected,
                    comparison: Comparison::Absolute,
                };
                let record = || {
                    if matches!(kind, Kind::SparseWide) {
                        observe::<32>(kind, seed)
                    } else {
                        observe::<1>(kind, seed)
                    }
                };
                match input.stage {
                    Stage::Plan => output.plan(config, &work)?,
                    Stage::Verify => output.check(
                        &work,
                        Datum {
                            units_per_iter: 1,
                            digest: record()?.digest,
                        },
                    )?,
                    Stage::Space if kind.lane() == Stage::Space => {
                        let r = record()?;
                        record_table(output, &work, 0, r.nodes)?;
                        record_table(output, &work, 1, r.edges)?;
                    }
                    Stage::Failure if kind.lane() == Stage::Failure => {
                        let r = record()?;
                        output.failure(
                            &work,
                            Failure {
                                step: 2,
                                cause: "injected-exhausted",
                                expected: true,
                                completed: 1,
                                returned: 1,
                                live_before: r.edges.requested_bytes as u64,
                                live_after: r.edges.requested_bytes as u64,
                                digest: r.digest,
                            },
                        )?;
                        if r.renewals != 1 {
                            return Err(Error::other(
                                "failure failed to reach exactly one renewal attempt",
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}
