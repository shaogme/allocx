//! Wire v1 transports local node ordinals and the logical edges, never actual slot keys.
use core::{
    fmt::{self, Formatter},
    marker::PhantomData,
};

use crate::{DefaultTag, Directed, Direction, Graph, LinkErrorKind, NodeId};
use allocx_core::{Release, ReserveError};
use allocx_vec::Vec;
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{DeserializeSeed, Error as DeError, SeqAccess, Visitor},
    ser::{Error as SerError, SerializeSeq, SerializeTuple},
};

/// Prepared, versioned logical multigraph snapshot; the index belongs to the explicit scratch
/// domain. Immutable borrowing pins topology, not storage addresses. Iteration order outside
/// this snapshot (including neighbors and searches) is not part of the protocol.
pub struct GraphSnapshot<'a, G, S: Release, Tag = DefaultTag> {
    graph: &'a G,
    ids: Vec<NodeId<Tag>, S>,
}

struct Nodes<'a, N, E, AN: Release, AE: Release, D: Direction, Tag> {
    graph: &'a Graph<N, E, AN, AE, D, Tag>,
    ids: &'a [NodeId<Tag>],
}

struct Edges<'a, N, E, AN: Release, AE: Release, D: Direction, Tag> {
    graph: &'a Graph<N, E, AN, AE, D, Tag>,
    ids: &'a [NodeId<Tag>],
}

/// Decodes one logical multigraph into newly issued destination keys. Existing IDs (including
/// IDs nested in weights), adjacency order and traversal order are not transferred.
pub struct GraphSeed<N, E, AN, AE, S, D = Directed, Tag = DefaultTag> {
    nodes: AN,
    edges: AE,
    scratch: S,
    max_nodes: usize,
    max_edges: usize,
    marker: PhantomData<fn(N, E, D) -> Tag>,
}

struct Seq<V>(V);

struct ReadNodes<'a, N, E, AN: Release, AE: Release, S: Release, D: Direction, Tag> {
    graph: &'a mut Graph<N, E, AN, AE, D, Tag>,
    ids: &'a mut Vec<NodeId<Tag>, S>,
    max: usize,
}

struct ReadEdges<'a, N, E, AN: Release, AE: Release, D: Direction, Tag> {
    graph: &'a mut Graph<N, E, AN, AE, D, Tag>,
    ids: &'a [NodeId<Tag>],
    max: usize,
}

struct Excess(&'static str);

struct WireEdge<E> {
    from: u64,
    to: u64,
    weight: E,
}

struct LinkSeed<'a, N, E, AN: Release, AE: Release, D: Direction, Tag> {
    graph: &'a mut Graph<N, E, AN, AE, D, Tag>,
    ids: &'a [NodeId<Tag>],
}

impl<'a, N, E, AN: Release, AE: Release, S: Release, D: Direction, Tag>
    GraphSnapshot<'a, Graph<N, E, AN, AE, D, Tag>, S, Tag>
{
    pub(super) fn prepare(
        graph: &'a Graph<N, E, AN, AE, D, Tag>,
        scratch: S,
    ) -> Result<Self, ReserveError> {
        let mut ids = Vec::try_with_capacity_in(graph.node_count(), scratch)?;
        for (node, _) in graph.nodes() {
            ids.try_push(node).map_err(|e| e.error())?;
        }
        ids.as_mut_slice()
            .sort_unstable_by_key(|id| id.key().slot_index());
        Ok(Self { graph, ids })
    }
}

impl<N: Serialize, E: Serialize, AN: Release, AE: Release, S: Release, D: Direction, Tag> Serialize
    for GraphSnapshot<'_, Graph<N, E, AN, AE, D, Tag>, S, Tag>
{
    fn serialize<Out: Serializer>(&self, s: Out) -> Result<Out::Ok, Out::Error> {
        let mut tuple = s.serialize_tuple(4)?;
        tuple.serialize_element(&1u8)?;
        tuple.serialize_element(&D::DIRECTED)?;
        tuple.serialize_element(&Nodes {
            graph: self.graph,
            ids: self.ids.as_slice(),
        })?;
        tuple.serialize_element(&Edges {
            graph: self.graph,
            ids: self.ids.as_slice(),
        })?;
        tuple.end()
    }
}

impl<N: Serialize, E, AN: Release, AE: Release, D: Direction, Tag> Serialize
    for Nodes<'_, N, E, AN, AE, D, Tag>
{
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(self.ids.len()))?;
        for &id in self.ids {
            seq.serialize_element(
                self.graph
                    .node(id)
                    .ok_or_else(|| S::Error::custom("snapshot node unavailable"))?,
            )?;
        }
        seq.end()
    }
}

impl<N, E: Serialize, AN: Release, AE: Release, D: Direction, Tag> Serialize
    for Edges<'_, N, E, AN, AE, D, Tag>
{
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(self.graph.edge_count()))?;
        for edge in self.graph.edges() {
            let [u, v] = edge.endpoints();
            let ord = |k: NodeId<Tag>| {
                let i = self
                    .ids
                    .binary_search_by_key(&k.key().slot_index(), |n| n.key().slot_index())
                    .ok()
                    .filter(|&i| self.ids[i] == k)
                    .ok_or_else(|| S::Error::custom("snapshot endpoint unavailable"))?;
                u64::try_from(i).map_err(|_| S::Error::custom("snapshot ordinal exceeds u64"))
            };
            seq.serialize_element(&WireEdge {
                from: ord(u)?,
                to: ord(v)?,
                weight: edge.weight(),
            })?;
        }
        seq.end()
    }
}

impl<N, E, AN, AE, S, D, Tag> GraphSeed<N, E, AN, AE, S, D, Tag> {
    /// Selects the independent node, edge, and temporary ordinal-map domains.
    pub const fn with_allocators(nodes: AN, edges: AE, scratch: S) -> Self {
        Self {
            nodes,
            edges,
            scratch,
            max_nodes: usize::MAX,
            max_edges: usize::MAX,
            marker: PhantomData,
        }
    }

    /// Caps actual node and edge counts; these are not byte limits on arbitrary payloads.
    pub const fn with_limits(mut self, nodes: usize, edges: usize) -> Self {
        self.max_nodes = nodes;
        self.max_edges = edges;
        self
    }
}

impl<
    'de,
    N: Deserialize<'de>,
    E: Deserialize<'de>,
    AN: Release,
    AE: Release,
    S: Release,
    D: Direction,
    Tag,
> DeserializeSeed<'de> for GraphSeed<N, E, AN, AE, S, D, Tag>
{
    type Value = Graph<N, E, AN, AE, D, Tag>;

    fn deserialize<In: Deserializer<'de>>(self, d: In) -> Result<Self::Value, In::Error> {
        d.deserialize_tuple(4, self)
    }
}

impl<
    'de,
    N: Deserialize<'de>,
    E: Deserialize<'de>,
    AN: Release,
    AE: Release,
    S: Release,
    D: Direction,
    Tag,
> Visitor<'de> for GraphSeed<N, E, AN, AE, S, D, Tag>
{
    type Value = Graph<N, E, AN, AE, D, Tag>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("a v1 graph snapshot (version, directed, nodes, edges)")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut s: I) -> Result<Self::Value, I::Error> {
        if s.next_element::<u8>()? != Some(1) {
            return Err(I::Error::custom("expected graph snapshot version 1"));
        }
        if s.next_element::<bool>()? != Some(D::DIRECTED) {
            return Err(I::Error::custom("incompatible graph direction"));
        }
        let mut graph = Graph::with_tag_and_allocators(self.nodes, self.edges);
        let mut ids = Vec::new_in(self.scratch);
        s.next_element_seed(Seq(ReadNodes {
            graph: &mut graph,
            ids: &mut ids,
            max: self.max_nodes,
        }))?
        .ok_or_else(|| I::Error::custom("missing graph nodes"))?;
        s.next_element_seed(Seq(ReadEdges {
            graph: &mut graph,
            ids: ids.as_slice(),
            max: self.max_edges,
        }))?
        .ok_or_else(|| I::Error::custom("missing graph edges"))?;
        Ok(graph)
    }
}

impl<'de, V: Visitor<'de>> DeserializeSeed<'de> for Seq<V> {
    type Value = V::Value;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self.0)
    }
}

impl<'de, N: Deserialize<'de>, E, AN: Release, AE: Release, S: Release, D: Direction, Tag>
    Visitor<'de> for ReadNodes<'_, N, E, AN, AE, S, D, Tag>
{
    type Value = ();

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("node values")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut s: I) -> Result<(), I::Error> {
        while self.graph.node_count() < self.max {
            let Some(n) = s.next_element()? else {
                return Ok(());
            };
            let id = self
                .graph
                .try_add_node(n)
                .map_err(|e| I::Error::custom(e.error()))?;
            self.ids
                .try_push(id)
                .map_err(|e| I::Error::custom(e.error()))?;
        }
        s.next_element_seed(Excess("graph node limit exceeded"))?;
        Ok(())
    }
}

impl<'de, N, E: Deserialize<'de>, AN: Release, AE: Release, D: Direction, Tag> Visitor<'de>
    for ReadEdges<'_, N, E, AN, AE, D, Tag>
{
    type Value = ();

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("edge triples of source ordinal, target ordinal, and weight")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut s: I) -> Result<(), I::Error> {
        while self.graph.edge_count() < self.max {
            if s.next_element_seed(LinkSeed {
                graph: self.graph,
                ids: self.ids,
            })?
            .is_none()
            {
                return Ok(());
            }
        }
        s.next_element_seed(Excess("graph edge limit exceeded"))?;
        Ok(())
    }
}

impl<'de> DeserializeSeed<'de> for Excess {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, _: D) -> Result<Self::Value, D::Error> {
        Err(D::Error::custom(self.0))
    }
}

impl<E: Serialize> Serialize for WireEdge<E> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut edge = s.serialize_tuple(3)?;
        edge.serialize_element(&self.from)?;
        edge.serialize_element(&self.to)?;
        edge.serialize_element(&self.weight)?;
        edge.end()
    }
}

impl<'de, N, E: Deserialize<'de>, AN: Release, AE: Release, D: Direction, Tag> DeserializeSeed<'de>
    for LinkSeed<'_, N, E, AN, AE, D, Tag>
{
    type Value = ();

    fn deserialize<In: Deserializer<'de>>(self, d: In) -> Result<(), In::Error> {
        d.deserialize_tuple(3, self)
    }
}

impl<'de, N, E: Deserialize<'de>, AN: Release, AE: Release, D: Direction, Tag> Visitor<'de>
    for LinkSeed<'_, N, E, AN, AE, D, Tag>
{
    type Value = ();

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("an edge (source ordinal, target ordinal, value)")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut s: I) -> Result<(), I::Error> {
        let mut endpoint = || {
            let i = s
                .next_element::<u64>()?
                .ok_or_else(|| I::Error::custom("missing graph endpoint"))?;
            usize::try_from(i)
                .ok()
                .and_then(|index| self.ids.get(index))
                .copied()
                .ok_or_else(|| I::Error::custom("graph endpoint ordinal out of range"))
        };
        let source = endpoint()?;
        let target = endpoint()?;
        let weight = s
            .next_element()?
            .ok_or_else(|| I::Error::custom("missing graph edge weight"))?;
        self.graph
            .try_link(source, target, weight)
            .map_err(|e| match e.kind() {
                LinkErrorKind::Reserve(err) => I::Error::custom(err),
                _ => I::Error::custom("graph endpoint unavailable"),
            })?;
        Ok(())
    }
}
