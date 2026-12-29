use std::io::{Error, Result};

use allocx_bench::{Datum, HostSystem};
use allocx_graph::{
    BfsScratch, DefaultTag, DfsScratch, Direction, EdgeId, Graph, NodeId, ReservePolicy,
};
use petgraph::{
    Directed as UpDirected, EdgeType,
    graph::{EdgeIndex, Graph as DenseGraph, NodeIndex},
    stable_graph::StableGraph,
    visit::{Bfs, Dfs, VisitMap, Visitable},
};

pub struct Weight<const WORDS: usize> {
    words: [u64; WORDS],
}

pub trait Fixture<const WORDS: usize>: Sized {
    type Node: Copy;

    type Edge: Copy;

    fn with_capacity(nodes: usize, edges: usize) -> Result<Self>;

    fn add_node(&mut self, weight: u64) -> Result<Self::Node>;

    fn add_edge(
        &mut self,
        a: Self::Node,
        b: Self::Node,
        weight: Weight<WORDS>,
    ) -> Result<Self::Edge>;

    fn remove_edge(&mut self, key: Self::Edge) -> Option<Weight<WORDS>>;

    fn sum(&self) -> u64;

    fn edge_count(&self) -> usize;
}

pub type Direct<D, const WORDS: usize> = Graph<u64, Weight<WORDS>, HostSystem, HostSystem, D>;

pub struct DirectWalk;

impl<const WORDS: usize> Clone for Weight<WORDS> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<const WORDS: usize> Copy for Weight<WORDS> {}

impl<const WORDS: usize> Weight<WORDS> {
    pub fn seeded(value: u64) -> Self {
        Self {
            words: [value; WORDS],
        }
    }

    #[inline]
    pub fn digest(self) -> u64 {
        self.words[0].rotate_left(13) ^ self.words[WORDS - 1]
    }
}

impl<D: Direction, const WORDS: usize> Fixture<WORDS> for Direct<D, WORDS> {
    type Node = NodeId;
    type Edge = EdgeId;

    fn with_capacity(nodes: usize, edges: usize) -> Result<Self> {
        let mut graph = Self::with_allocators(HostSystem, HostSystem);
        graph
            .try_reserve_nodes_with(nodes, ReservePolicy::exact())
            .map_err(Error::other)?;
        graph
            .try_reserve_edges_with(edges, ReservePolicy::exact())
            .map_err(Error::other)?;
        Ok(graph)
    }

    fn add_node(&mut self, weight: u64) -> Result<Self::Node> {
        self.try_add_node(weight)
            .map_err(|error| Error::other(error.error()))
    }

    fn add_edge(
        &mut self,
        a: Self::Node,
        b: Self::Node,
        weight: Weight<WORDS>,
    ) -> Result<Self::Edge> {
        self.try_link(a, b, weight)
            .map_err(|error| Error::other(format!("{:?}", error.kind())))
    }

    fn remove_edge(&mut self, key: Self::Edge) -> Option<Weight<WORDS>> {
        self.unlink(key)
    }

    fn sum(&self) -> u64 {
        self.edges()
            .fold(0, |acc, edge| acc.wrapping_add(edge.weight().digest()))
    }

    fn edge_count(&self) -> usize {
        self.edge_count()
    }
}

impl<P: EdgeType, const WORDS: usize> Fixture<WORDS> for StableGraph<u64, Weight<WORDS>, P> {
    type Node = NodeIndex;
    type Edge = EdgeIndex;

    fn with_capacity(nodes: usize, edges: usize) -> Result<Self> {
        Ok(Self::with_capacity(nodes, edges))
    }

    fn add_node(&mut self, weight: u64) -> Result<Self::Node> {
        self.try_add_node(weight).map_err(Error::other)
    }

    fn add_edge(
        &mut self,
        a: Self::Node,
        b: Self::Node,
        weight: Weight<WORDS>,
    ) -> Result<Self::Edge> {
        self.try_add_edge(a, b, weight).map_err(Error::other)
    }

    fn remove_edge(&mut self, key: Self::Edge) -> Option<Weight<WORDS>> {
        self.remove_edge(key)
    }

    fn sum(&self) -> u64 {
        self.edge_weights()
            .fold(0, |acc, edge| acc.wrapping_add(edge.digest()))
    }

    fn edge_count(&self) -> usize {
        self.edge_count()
    }
}

impl<P: EdgeType, const WORDS: usize> Fixture<WORDS> for DenseGraph<u64, Weight<WORDS>, P> {
    type Node = NodeIndex;
    type Edge = EdgeIndex;

    fn with_capacity(nodes: usize, edges: usize) -> Result<Self> {
        Ok(Self::with_capacity(nodes, edges))
    }

    fn add_node(&mut self, weight: u64) -> Result<Self::Node> {
        self.try_add_node(weight).map_err(Error::other)
    }

    fn add_edge(
        &mut self,
        a: Self::Node,
        b: Self::Node,
        weight: Weight<WORDS>,
    ) -> Result<Self::Edge> {
        self.try_add_edge(a, b, weight).map_err(Error::other)
    }

    fn remove_edge(&mut self, key: Self::Edge) -> Option<Weight<WORDS>> {
        self.remove_edge(key)
    }

    fn sum(&self) -> u64 {
        self.edge_weights()
            .fold(0, |acc, edge| acc.wrapping_add(edge.digest()))
    }

    fn edge_count(&self) -> usize {
        self.edge_count()
    }
}

impl DirectWalk {
    fn digest<D: Direction, const WORDS: usize>(
        graph: &Direct<D, WORDS>,
        walk: impl Iterator<Item = NodeId>,
    ) -> Result<Datum> {
        let mut units_per_iter = 0;
        let mut digest = 0_u64;
        for key in walk {
            let value = graph
                .node(key)
                .ok_or_else(|| Error::other("walk returned a dead node"))?;
            digest = digest.wrapping_add(*value);
            units_per_iter += 1;
        }
        Ok(Datum {
            units_per_iter,
            digest,
        })
    }

    pub fn bfs<D: Direction, const WORDS: usize>(
        graph: &Direct<D, WORDS>,
        start: NodeId,
        scratch: &mut BfsScratch<HostSystem, HostSystem>,
    ) -> Result<Datum> {
        Self::digest(graph, graph.try_bfs(start, scratch).map_err(Error::other)?)
    }

    pub fn dfs<D: Direction, const WORDS: usize>(
        graph: &Direct<D, WORDS>,
        start: NodeId,
        scratch: &mut DfsScratch<HostSystem, HostSystem, DefaultTag, D>,
    ) -> Result<Datum> {
        Self::digest(graph, graph.try_dfs(start, scratch).map_err(Error::other)?)
    }
}

pub struct StableWalk;

impl StableWalk {
    pub fn dfs<P: EdgeType, const WORDS: usize>(
        graph: &StableGraph<u64, Weight<WORDS>, P>,
        start: NodeIndex,
        dfs: &mut Dfs<NodeIndex, <StableGraph<u64, Weight<WORDS>, UpDirected> as Visitable>::Map>,
    ) -> Datum {
        dfs.reset(graph);
        dfs.move_to(start);
        let mut digest = 0_u64;
        let mut units_per_iter = 0;
        while let Some(key) = dfs.next(graph) {
            digest = digest.wrapping_add(graph[key]);
            units_per_iter += 1;
        }
        Datum {
            digest,
            units_per_iter,
        }
    }

    pub fn bfs<P: EdgeType, const WORDS: usize>(
        graph: &StableGraph<u64, Weight<WORDS>, P>,
        start: NodeIndex,
        bfs: &mut Bfs<NodeIndex, <StableGraph<u64, Weight<WORDS>, UpDirected> as Visitable>::Map>,
    ) -> Datum {
        graph.reset_map(&mut bfs.discovered);
        bfs.stack.clear();
        bfs.discovered.visit(start);
        bfs.stack.push_back(start);
        let mut digest = 0_u64;
        let mut units_per_iter = 0_u64;
        while let Some(key) = bfs.next(graph) {
            digest = digest.wrapping_add(graph[key]);
            units_per_iter += 1;
        }
        Datum {
            digest,
            units_per_iter,
        }
    }
}
