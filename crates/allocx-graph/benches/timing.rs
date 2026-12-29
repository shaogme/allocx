use std::{
    hint::black_box,
    io::{Error, Result},
    time::{Duration, Instant},
};

use allocx_bench::{BenchConfig, Comparison, Datum, HostSystem, Output, Stage, Workload};
use allocx_graph::{BfsScratch, DfsScratch, Direction};
use petgraph::{
    EdgeType,
    graph::Graph as DenseGraph,
    stable_graph::StableGraph,
    visit::{Bfs, Dfs},
};

use super::fixture::{Direct, DirectWalk, Fixture, StableWalk, Weight};

type Check = Result<(Datum, Duration)>;

#[derive(Clone, Copy)]
enum Work {
    ChainBfs,
    StarBfs,
    ChainDfs,
    StarDfs,
    RingDfs,
    ChurnNewest,
    ChurnOldest,
    PrefundedInsert,
    Grow,
    ScanAll,
    ScanSparse,
}

#[derive(Clone, Copy)]
struct Case {
    id: &'static str,
    work: Work,
    large: bool,
    dense: bool,
    fanout: usize,
}

struct Trace<const WORDS: usize> {
    case: Case,
    seed: u64,
    weights: Vec<Weight<WORDS>>,
}

struct Prepared<F, const WORDS: usize>
where
    F: Fixture<WORDS>,
{
    graph: F,
    nodes: Vec<F::Node>,
    edges: Vec<F::Edge>,
}

const CASES: [Case; 17] = [
    Case::new("graph.churn.newest-1", Work::ChurnNewest, 1),
    Case::new("graph.churn.newest-16", Work::ChurnNewest, 16),
    Case::new("graph.churn.oldest-16", Work::ChurnOldest, 16),
    Case::new("graph.churn.oldest-256", Work::ChurnOldest, 256),
    Case::new("graph.churn.oldest-4096", Work::ChurnOldest, 4096),
    Case::new("graph.churn.oldest-wide", Work::ChurnOldest, 256).wide(),
    Case::new("graph.insert.prefunded", Work::PrefundedInsert, 0),
    Case::new("graph.insert.grow", Work::Grow, 0),
    Case::new("graph.scan.full", Work::ScanAll, 0),
    Case::new("graph.scan.sparse-wide", Work::ScanSparse, 0).wide(),
    Case::new("graph.bfs.chain", Work::ChainBfs, 0),
    Case::new("graph.bfs.star", Work::StarBfs, 0),
    Case::new("graph.dfs.chain", Work::ChainDfs, 0),
    Case::new("graph.dfs.star", Work::StarDfs, 0),
    Case::new("graph.dfs.ring", Work::RingDfs, 0),
    Case::new("graph.dense.insert-prefunded", Work::PrefundedInsert, 0).dense(),
    Case::new("graph.dense.scan-full", Work::ScanAll, 0).dense(),
];

impl Case {
    const fn new(id: &'static str, work: Work, fanout: usize) -> Self {
        Self {
            id,
            work,
            fanout,
            large: false,
            dense: false,
        }
    }

    const fn wide(mut self) -> Self {
        self.large = true;
        self
    }

    const fn dense(mut self) -> Self {
        self.dense = true;
        self
    }

    fn setup(self) -> &'static str {
        match self.work {
            Work::ChurnNewest => {
                "pre-filled star; repeatedly unlink known newest ID and relink same endpoints"
            }
            Work::ChurnOldest => {
                "pre-filled star; rotate known oldest IDs, relink at head; no endpoint search"
            }
            Work::PrefundedInsert => {
                "pre-reserved node and edge tables; insert all node and edge weights"
            }
            Work::Grow => "empty graph; includes both tables' actual growth",
            Work::ScanAll => "full star; scan physical live edge table",
            Work::ScanSparse => "fixed historical edge span, keep every eighth large edge",
            Work::ChainBfs => {
                "chain; reused bitmap and queue; includes reset and visited-weight sum"
            }
            Work::ChainDfs => "chain; walk and sum with reused depth-first stack",
            Work::StarDfs => "star; walk and sum with reused depth-first stack",
            Work::RingDfs => "cycle; walk and sum with reused depth-first stack",
            Work::StarBfs => "star; reused bitmap and queue; includes reset and visited-weight sum",
        }
    }

    const fn unit(self) -> &'static str {
        match self.work {
            Work::ChurnNewest | Work::ChurnOldest => "unlink+link",
            Work::PrefundedInsert | Work::Grow => "node-or-edge-insertion",
            Work::ScanAll | Work::ScanSparse => "live-edge-scanned",
            Work::ChainBfs | Work::StarBfs | Work::ChainDfs | Work::StarDfs | Work::RingDfs => {
                "live-node-visited"
            }
        }
    }
}

impl<const WORDS: usize> Trace<WORDS> {
    fn new(case: Case, seed: u64, size: usize) -> Self {
        let degree = if case.fanout == 0 {
            size
        } else {
            case.fanout.min(size)
        };
        let weights = (0..degree)
            .map(|i| Weight::seeded((i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ seed))
            .collect();
        Self {
            case,
            seed,
            weights,
        }
    }

    fn expected(&self) -> Datum {
        let n = self.weights.len();
        let sum = |weights: &[Weight<WORDS>]| {
            weights
                .iter()
                .copied()
                .map(Weight::digest)
                .fold(0_u64, u64::wrapping_add)
        };
        let digest = match self.case.work {
            Work::ChurnNewest => self.weights[n - 1].digest().wrapping_mul(n as u64),
            Work::ScanSparse => self
                .weights
                .iter()
                .step_by(8)
                .copied()
                .map(Weight::digest)
                .fold(0_u64, u64::wrapping_add),
            Work::ChainBfs | Work::StarBfs | Work::ChainDfs | Work::StarDfs | Work::RingDfs => {
                (0..=n as u64).fold(0, |sum: u64, v| sum.wrapping_add(v ^ self.seed))
            }
            _ => sum(&self.weights),
        };
        let units = match self.case.work {
            Work::ScanSparse => n.div_ceil(8),
            Work::PrefundedInsert | Work::Grow => 2 * n + 1,
            Work::ChainBfs | Work::StarBfs | Work::ChainDfs | Work::StarDfs | Work::RingDfs => {
                n + 1
            }
            _ => n,
        };
        Datum {
            units_per_iter: units as u64,
            digest,
        }
    }

    fn prepared<F: Fixture<WORDS>>(&self, reserved: bool) -> Result<Prepared<F, WORDS>> {
        let degree = self.weights.len();
        let graph = if reserved {
            F::with_capacity(
                degree + 1,
                degree + usize::from(matches!(self.case.work, Work::RingDfs)),
            )?
        } else {
            F::with_capacity(0, 0)?
        };
        Ok(Prepared {
            graph,
            nodes: Vec::with_capacity(degree + 1),
            edges: Vec::with_capacity(degree),
        })
    }

    fn fill<F: Fixture<WORDS>>(&self, prepared: &mut Prepared<F, WORDS>) -> Result<()> {
        for index in 0..=self.weights.len() {
            prepared.nodes.push(
                prepared
                    .graph
                    .add_node(black_box(index as u64 ^ self.seed))?,
            );
        }
        for (index, &weight) in self.weights.iter().enumerate() {
            let a = if matches!(
                self.case.work,
                Work::ChainBfs | Work::ChainDfs | Work::RingDfs
            ) {
                index
            } else {
                0
            };
            prepared.edges.push(prepared.graph.add_edge(
                prepared.nodes[a],
                prepared.nodes[index + 1],
                black_box(weight),
            )?);
        }
        if matches!(self.case.work, Work::RingDfs) {
            let end = prepared.nodes[self.weights.len()];
            let root = prepared.nodes[0];
            prepared.edges.push(
                prepared
                    .graph
                    .add_edge(end, root, Weight::seeded(self.seed))?,
            );
        }
        Ok(())
    }

    fn churn<F: Fixture<WORDS>>(&self, prepared: &mut Prepared<F, WORDS>) -> Result<u64> {
        let n = self.weights.len();
        let root = prepared.nodes[0];
        let mut digest = 0_u64;
        for pos in 0..n {
            let index = if matches!(self.case.work, Work::ChurnNewest) {
                n - 1
            } else {
                pos
            };
            let removed = prepared
                .graph
                .remove_edge(black_box(prepared.edges[index]))
                .ok_or_else(|| Error::other("known edge went absent"))?;
            digest = digest.wrapping_add(black_box(removed).digest());
            prepared.edges[index] =
                prepared
                    .graph
                    .add_edge(root, prepared.nodes[index + 1], removed)?;
        }
        Ok(digest)
    }

    fn insert_for<F: Fixture<WORDS>>(&self, n: usize) -> Check {
        let mut elapsed = Duration::ZERO;
        let mut digest = 0;
        for _ in 0..n {
            let mut trial = self.prepared::<F>(matches!(self.case.work, Work::PrefundedInsert))?;
            let start = Instant::now();
            self.fill(&mut trial)?;
            elapsed += start.elapsed();
            digest = trial.graph.sum();
            if trial.graph.edge_count() != self.weights.len() {
                return Err(Error::other("insert lost a live edge"));
            }
        }
        Ok((
            Datum {
                digest,
                units_per_iter: 2 * self.weights.len() as u64 + 1,
            },
            elapsed,
        ))
    }

    fn other_for<F: Fixture<WORDS>>(&self, n: usize) -> Check {
        let mut trial = self.prepared::<F>(true)?;
        self.fill(&mut trial)?;
        if matches!(self.case.work, Work::ScanSparse) {
            for (i, &key) in trial.edges.iter().enumerate() {
                if i % 8 != 0 {
                    let _ = trial
                        .graph
                        .remove_edge(key)
                        .ok_or_else(|| Error::other("missing sparse key"))?;
                }
            }
        }
        let mut digest = 0;
        let start = Instant::now();
        for _ in 0..n {
            digest = black_box(match self.case.work {
                Work::ChurnNewest | Work::ChurnOldest => self.churn(&mut trial)?,
                _ => black_box(&trial.graph).sum(),
            });
        }
        let elapsed = start.elapsed();
        if trial.graph.edge_count() as u64 != self.expected().units_per_iter {
            return Err(Error::other(
                "mutation or sparse traversal changed live count",
            ));
        }
        if matches!(self.case.work, Work::ChurnNewest | Work::ChurnOldest) {
            let before = self
                .weights
                .iter()
                .map(|weight| weight.digest())
                .fold(0, u64::wrapping_add);
            if trial.graph.sum() != before {
                return Err(Error::other("churn changed weights"));
            }
        }
        Ok((
            Datum {
                digest,
                units_per_iter: trial.graph.edge_count() as u64,
            },
            elapsed,
        ))
    }

    fn measure<F: Fixture<WORDS>>(&self, n: usize) -> Check {
        if matches!(self.case.work, Work::Grow | Work::PrefundedInsert) {
            self.insert_for::<F>(n)
        } else {
            self.other_for::<F>(n)
        }
    }

    fn walk_direct<D: Direction>(&self, n: usize) -> Check {
        let mut trial = self.prepared::<Direct<D, WORDS>>(true)?;
        self.fill(&mut trial)?;
        if matches!(
            self.case.work,
            Work::ChainDfs | Work::RingDfs | Work::StarDfs
        ) {
            let root = trial.nodes[0];
            let mut scratch = DfsScratch::with_allocators(HostSystem, HostSystem);
            let mut datum = DirectWalk::dfs(&trial.graph, root, &mut scratch)?;
            let start = Instant::now();
            for _ in 0..n {
                datum = black_box(DirectWalk::dfs(
                    black_box(&trial.graph),
                    root,
                    &mut scratch,
                )?);
            }
            return Ok((datum, start.elapsed()));
        }
        let mut scratch = BfsScratch::with_allocators(HostSystem, HostSystem);
        let root = trial.nodes[0];
        let _ = DirectWalk::bfs(&trial.graph, root, &mut scratch)?;
        let mut datum = self.expected();
        let start = Instant::now();
        for _ in 0..n {
            datum = black_box(DirectWalk::bfs(
                black_box(&trial.graph),
                root,
                &mut scratch,
            )?);
        }
        Ok((datum, start.elapsed()))
    }

    fn walk_stable<P: EdgeType>(&self, n: usize) -> Check {
        let mut trial = self.prepared::<StableGraph<u64, Weight<WORDS>, P>>(true)?;
        self.fill(&mut trial)?;
        let start_node = trial.nodes[0];
        if matches!(
            self.case.work,
            Work::ChainDfs | Work::RingDfs | Work::StarDfs
        ) {
            let mut workspace = Dfs::new(&trial.graph, start_node);
            let mut datum = StableWalk::dfs(&trial.graph, start_node, &mut workspace);
            let start = Instant::now();
            for _ in 0..n {
                datum = black_box(StableWalk::dfs(
                    black_box(&trial.graph),
                    start_node,
                    &mut workspace,
                ));
            }
            return Ok((datum, start.elapsed()));
        }
        let mut workspace = Bfs::new(&trial.graph, start_node);
        let _ = StableWalk::bfs(&trial.graph, start_node, &mut workspace);
        let mut datum = self.expected();
        let start = Instant::now();
        for _ in 0..n {
            datum = black_box(StableWalk::bfs(
                black_box(&trial.graph),
                start_node,
                &mut workspace,
            ));
        }
        Ok((datum, start.elapsed()))
    }

    fn time<D: Direction, P: EdgeType>(
        &self,
        config: &BenchConfig,
        output: &mut Output,
    ) -> Result<()> {
        let expected = self.expected();
        let work = Workload {
            id: self.case.id,
            lane: Stage::Timing,
            seed: self.seed,
            items: self.weights.len() as u64,
            unit: self.case.unit(),
            setup: self.case.setup(),
            trace_digest: self.seed ^ ((self.weights.len() as u64) << 32) ^ (WORDS as u64),
            allocator: "System; allocate/copy/release on both sides",
            expected,
            comparison: Comparison::Paired(if self.case.dense {
                "petgraph-0.8.3-Graph"
            } else {
                "petgraph-0.8.3-StableGraph"
            }),
        };
        let walking = matches!(
            self.case.work,
            Work::ChainBfs | Work::StarBfs | Work::ChainDfs | Work::StarDfs | Work::RingDfs
        );
        let reference = |n| {
            if walking {
                self.walk_stable::<P>(n)
            } else if self.case.dense {
                self.measure::<DenseGraph<u64, Weight<WORDS>, P>>(n)
            } else {
                self.measure::<StableGraph<u64, Weight<WORDS>, P>>(n)
            }
        };
        let candidate = |n| {
            if walking {
                self.walk_direct::<D>(n)
            } else {
                self.measure::<Direct<D, WORDS>>(n)
            }
        };
        match config.inputs().stage {
            Stage::Plan => output.plan(config, &work),
            Stage::Verify => {
                let (baseline, _) = reference(1)?;
                if baseline.digest != expected.digest
                    || baseline.units_per_iter != expected.units_per_iter
                {
                    return Err(Error::other(
                        "reference disagrees with the independent weight/count oracle",
                    ));
                }
                output.check(&work, candidate(1)?.0)
            }
            Stage::Timing => output.execute_timed(config, &work, reference, candidate),
            _ => Err(Error::other("wrong graph timing stage")),
        }
    }
}

pub struct Timing;

impl Timing {
    pub fn run<D: Direction, P: EdgeType>(config: &BenchConfig, output: &mut Output) -> Result<()> {
        let input = config.inputs();
        let size = match (input.size.as_str(), input.items) {
            ("smoke", None) => 64,
            ("small", None) => 4096,
            ("custom", Some(n @ 1..=16_384)) => n,
            _ => {
                return Err(Error::other(
                    "graph timing covers smoke, small, or explicit items in 1..=16384",
                ));
            }
        };
        for &seed in &input.seeds {
            for case in CASES {
                if case.large {
                    Trace::<32>::new(case, seed, size).time::<D, P>(config, output)?;
                } else {
                    Trace::<1>::new(case, seed, size).time::<D, P>(config, output)?;
                }
            }
        }
        Ok(())
    }
}
