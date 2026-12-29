use allocx::{
    core::Release,
    graph::{BfsScratch, DefaultTag, DiGraph, Directed, GraphSeed},
};
use serde::de::DeserializeSeed;
use serde_json::{Deserializer, to_writer};
use std::{
    fmt,
    io::{self, Write},
};

const MAX_SERVICES: usize = 16;
const MAX_LINKS: usize = 32;
const ENTRY: u32 = 10;

pub(crate) struct Limits;

pub(crate) struct Network<A: Release> {
    graph: DiGraph<u32, u8, A, A>,
}

pub(crate) struct Impact {
    nodes: usize,
    links: usize,
    reachable: [u32; MAX_SERVICES],
    count: usize,
}

impl Limits {
    pub(crate) const fn bytes() -> usize {
        4096
    }
}

impl fmt::Display for Impact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "nodes={} links={} from={ENTRY} reachable={:?}",
            self.nodes,
            self.links,
            &self.reachable[..self.count]
        )
    }
}

impl<A: Release + Copy> Network<A> {
    pub(crate) fn fixture(a: A) -> io::Result<Self> {
        let mut graph = DiGraph::with_allocators(a, a);
        let mut add = |service| {
            graph
                .try_add_node(service)
                .map_err(|e| io::Error::other(e.error()))
        };
        let n10 = add(10)?;
        let n20 = add(20)?;
        let n30 = add(30)?;
        add(40)?;
        for (ends, weight) in [
            ([n10, n20], 1),
            ([n10, n20], 2),
            ([n20, n10], 3),
            ([n20, n30], 4),
        ] {
            graph
                .try_link(ends[0], ends[1], weight)
                .map_err(|_| io::Error::other("edge allocation failed"))?;
        }
        Ok(Self { graph })
    }

    pub(crate) fn impact<S: Release + Copy>(&self, scratch: S) -> io::Result<Impact> {
        let start = self
            .graph
            .nodes()
            .find(|(_, v)| **v == ENTRY)
            .ok_or_else(|| io::Error::other("missing entry service"))?
            .0;
        let mut visited = BfsScratch::with_allocators(scratch, scratch);
        let mut summary = Impact {
            nodes: self.graph.node_count(),
            links: self.graph.edge_count(),
            reachable: [0; MAX_SERVICES],
            count: 0,
        };
        for id in self
            .graph
            .try_bfs_out(start, &mut visited)
            .map_err(|_| io::Error::other("BFS scratch exhausted"))?
        {
            let dest = summary
                .reachable
                .get_mut(summary.count)
                .ok_or_else(|| io::Error::other("too many reachable services"))?;
            *dest = *self
                .graph
                .node(id)
                .ok_or_else(|| io::Error::other("invalid traversal node"))?;
            summary.count += 1;
        }
        summary.reachable[..summary.count].sort_unstable();
        Ok(summary)
    }

    pub(crate) fn export<S: Release>(&self, scratch: S, out: impl Write) -> io::Result<()> {
        let view = self
            .graph
            .try_snapshot_in(scratch)
            .map_err(io::Error::other)?;
        to_writer(out, &view).map_err(io::Error::other)
    }

    pub(crate) fn restore<S: Release>(
        &mut self,
        bytes: &[u8],
        candidate: A,
        scratch: S,
    ) -> io::Result<()> {
        if bytes.len() > Limits::bytes() {
            return Err(io::Error::other("snapshot exceeds byte limit"));
        }
        let mut deserializer = Deserializer::from_slice(bytes);
        let next = GraphSeed::<u32, u8, _, _, _, Directed, DefaultTag>::with_allocators(
            candidate, candidate, scratch,
        )
        .with_limits(MAX_SERVICES, MAX_LINKS)
        .deserialize(&mut deserializer)
        .map_err(io::Error::other)?;
        deserializer.end().map_err(io::Error::other)?;
        // At most 16 logical IDs. No auxiliary map, persisted keys or allocator identity.
        let mut services = [0; MAX_SERVICES];
        let mut live = 0;
        for (_, service) in next.nodes() {
            if services[..live].contains(service) {
                return Err(io::Error::other("duplicate business service ID"));
            }
            services[live] = *service;
            live += 1;
        }
        if !services[..live].contains(&ENTRY) {
            return Err(io::Error::other("missing entry service"));
        }
        self.graph = next;
        Ok(())
    }
}
