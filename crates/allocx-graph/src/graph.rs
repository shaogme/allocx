#[cfg(feature = "serde")]
use crate::{GraphSnapshot, SnapshotRef, SnapshotScratch};

use core::{iter::FusedIterator, marker::PhantomData};

use allocx_core::{PushError, Release, ReserveError, typed::ReservePolicy};
use allocx_slotmap::{DefaultTag, MissingKey, SlotKey, SlotMap, SlotPairMut};
use allocx_vec::Vec;

use super::{
    interface::{
        EdgeId, EdgeTag, ExtractNodeError, LinkError, LinkErrorKind, NodeId, NodeTag,
        TakeNodeError, TraversalError,
    },
    traversal::{Bfs, BfsScratch, Dfs, DfsScratch},
};

mod sealed {
    pub trait Sealed {}
}

/// Selects an orientation. Only the built-in orientations implement this trait.
pub trait Direction: sealed::Sealed {
    /// Whether matching and traversal follow the stored source-to-target direction.
    const DIRECTED: bool;
}

/// The source and target of an edge are distinct roles.
pub enum Directed {}

/// Its two endpoint roles describe storage, not a traversal direction.
pub enum Undirected {}

struct Links<Tag> {
    prev: Option<EdgeId<Tag>>,
    next: Option<EdgeId<Tag>>,
}

struct NodeRecord<N, Tag> {
    weight: N,
    head: [Option<EdgeId<Tag>>; 2],
}

struct EdgeRecord<E, Tag> {
    weight: E,
    nodes: [NodeId<Tag>; 2],
    links: [Links<Tag>; 2],
}

#[derive(Clone, Copy)]
enum Sides {
    Out,
    In,
    Both,
}

/// Owned traversal position; never contains references into a growable table.
pub(super) struct Cursor<Tag> {
    start: NodeId<Tag>,
    next: [Option<EdgeId<Tag>>; 2],
    skip_incoming_loop: bool,
}

/// Allocator-selected multigraph. Each edge has one weight and belongs to two endpoint lists.
pub struct Graph<N, E, AN: Release, AE: Release, D: Direction = Directed, Tag = DefaultTag> {
    nodes: SlotMap<NodeRecord<N, Tag>, AN, SlotKey<NodeTag<Tag>>>,
    edges: SlotMap<EdgeRecord<E, Tag>, AE, SlotKey<EdgeTag<Tag>>>,
    direction: PhantomData<D>,
}

/// Separately reported for the node and edge tables; granted bytes are not physical retention.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StorageStats {
    /// Number of live values.
    pub live: usize,
    /// Highest issued position plus one, including vacancies and retired slots.
    pub issued_slots: usize,
    /// Total complete slots addressable by the current grant.
    pub usable_slots: usize,
    /// Insertions possible without a new grant, absent other changes.
    pub insertion_headroom: usize,
    /// Exact bytes in the live allocation request, or zero.
    pub requested_bytes: usize,
    /// Accessible bytes authorized by the current grant, or zero.
    pub granted_bytes: usize,
}

/// A shared view of an edge, with endpoints in their stored roles.
pub struct EdgeRef<'a, E, Tag = DefaultTag> {
    id: EdgeId<Tag>,
    nodes: [NodeId<Tag>; 2],
    weight: &'a E,
}

/// A graph with directed edges.
pub type DiGraph<N, E, AN, AE, Tag = DefaultTag> = Graph<N, E, AN, AE, Directed, Tag>;
/// A graph with undirected edges.
pub type UnGraph<N, E, AN, AE, Tag = DefaultTag> = Graph<N, E, AN, AE, Undirected, Tag>;
/// Caller-owned output for `try_extract_node_into`, containing invalidated IDs and moved weights.
pub type RemovedEdges<E, A, Tag = DefaultTag> = Vec<(EdgeId<Tag>, E), A>;

/// An allocation-free iterator over edges incident to a node.
pub struct Edges<'a, E, AE: Release, Tag = DefaultTag> {
    edges: &'a SlotMap<EdgeRecord<E, Tag>, AE, SlotKey<EdgeTag<Tag>>>,
    cursor: Cursor<Tag>,
}

impl sealed::Sealed for Directed {}

impl sealed::Sealed for Undirected {}

impl Direction for Directed {
    const DIRECTED: bool = true;
}

impl Direction for Undirected {
    const DIRECTED: bool = false;
}

impl<N, E, AN: Release, AE: Release, D: Direction> Graph<N, E, AN, AE, D> {
    /// Constructs an empty graph without allocating. Use two shared borrows for one endpoint.
    pub fn with_allocators(nodes: AN, edges: AE) -> Self {
        Self::with_tag_and_allocators(nodes, edges)
    }
}

impl<N, E, AN: Release, AE: Release, D: Direction, Tag> Graph<N, E, AN, AE, D, Tag> {
    /// Constructs an empty graph with a caller-selected static key tag.
    pub fn with_tag_and_allocators(nodes: AN, edges: AE) -> Self {
        Self {
            nodes: SlotMap::with_key_in(nodes),
            edges: SlotMap::with_key_in(edges),
            direction: PhantomData,
        }
    }

    /// Prepares ordinal translation using O(live nodes) scratch entries, independent of
    /// historical slot span. Preparation scans the issued node slots and sorts live IDs.
    /// Encoding visits the stored nodes and scans issued edge slots; translating an endpoint
    /// takes O(log(live nodes)) time. The ordinal order is local to this snapshot.
    #[cfg(feature = "serde")]
    pub fn try_snapshot_in<S: Release>(
        &self,
        scratch: S,
    ) -> Result<GraphSnapshot<'_, Self, S, Tag>, ReserveError> {
        GraphSnapshot::prepare(self, scratch)
    }

    /// Rebuilds snapshot ordinals in a caller-owned reusable buffer. Failure preserves
    /// the scratch for retry, without publishing stale ordinals or changing the graph.
    #[cfg(feature = "serde")]
    pub fn try_snapshot_with<'a, S: Release>(
        &'a self,
        scratch: &'a mut SnapshotScratch<S, Tag>,
    ) -> Result<SnapshotRef<'a, Self, Tag>, ReserveError> {
        SnapshotRef::prepare(self, scratch)
    }

    /// The endpoint that owns the node table's request.
    pub const fn node_allocator(&self) -> &AN {
        self.nodes.allocator()
    }

    /// The endpoint that owns the edge table's request.
    pub const fn edge_allocator(&self) -> &AE {
        self.edges.allocator()
    }

    /// Number of live nodes.
    pub const fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Number of live edges, counting each loop once.
    pub const fn edge_count(&self) -> usize {
        self.edges.len()
    }

    /// Current node table occupancy and byte accounting.
    pub fn node_storage(&self) -> StorageStats {
        storage_stats(&self.nodes)
    }

    /// Current edge table occupancy and byte accounting.
    pub fn edge_storage(&self) -> StorageStats {
        storage_stats(&self.edges)
    }

    /// Prepares additional node insertions. Does not resize the edge table.
    pub fn try_reserve_nodes_with(
        &mut self,
        additional: usize,
        policy: ReservePolicy,
    ) -> Result<(), ReserveError> {
        self.nodes.try_reserve_with(additional, policy)
    }

    /// Prepares additional edge insertions. Does not resize the node table.
    pub fn try_reserve_edges_with(
        &mut self,
        additional: usize,
        policy: ReservePolicy,
    ) -> Result<(), ReserveError> {
        self.edges.try_reserve_with(additional, policy)
    }

    /// Inserts an isolated node, preserving the input on failure.
    pub fn try_add_node(&mut self, weight: N) -> Result<NodeId<Tag>, PushError<N>> {
        self.try_add_node_with_policy(weight, ReservePolicy::grow())
    }

    /// Adds an isolated node and returns its identity.
    ///
    /// # Panics
    /// Panics if the node table cannot reserve a slot.
    /// For a recoverable error use [`Self::try_add_node`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn add_node(&mut self, weight: N) -> NodeId<Tag> {
        if let Ok(value) = self.try_add_node(weight) {
            return value;
        }
        panic!("Graph node reservation failed")
    }

    /// Applies this policy only if the node table needs a new grant.
    pub fn try_add_node_with_policy(
        &mut self,
        weight: N,
        policy: ReservePolicy,
    ) -> Result<NodeId<Tag>, PushError<N>> {
        let node = NodeRecord {
            weight,
            head: [None; 2],
        };
        self.nodes
            .try_insert_with_policy(node, policy)
            .map(NodeId::from_key)
            .map_err(|error| PushError::new(error.error(), error.into_value().weight))
    }

    /// Adds a distinct edge, including if the endpoints coincide or a parallel edge exists.
    #[inline]
    pub fn try_link(
        &mut self,
        source: NodeId<Tag>,
        target: NodeId<Tag>,
        weight: E,
    ) -> Result<EdgeId<Tag>, LinkError<E>> {
        self.try_link_with_policy(source, target, weight, ReservePolicy::grow())
    }

    /// Links two live nodes and returns the identity of the new edge.
    ///
    /// # Panics
    /// Panics on an invalid source, invalid target, or edge reservation failure.
    /// For a recoverable error use [`Self::try_link`].
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn link_or_panic(
        &mut self,
        source: NodeId<Tag>,
        target: NodeId<Tag>,
        weight: E,
    ) -> EdgeId<Tag> {
        match self.try_link(source, target, weight) {
            Ok(value) => value,
            Err(error) => {
                let cause = error.kind();
                drop(error);
                match cause {
                    LinkErrorKind::InvalidSource => panic!("Graph link source is not live"),
                    LinkErrorKind::InvalidTarget => panic!("Graph link target is not live"),
                    LinkErrorKind::Reserve(_) => panic!("Graph link reservation failed"),
                }
            }
        }
    }

    /// Validates endpoints before issuing storage; on refusal, topology and both grants are unchanged.
    #[inline]
    pub fn try_link_with_policy(
        &mut self,
        source: NodeId<Tag>,
        target: NodeId<Tag>,
        weight: E,
        policy: ReservePolicy,
    ) -> Result<EdgeId<Tag>, LinkError<E>> {
        // The two node-head fields are disjoint even for a self-loop, and an
        // issue in the edge table cannot invalidate a borrow of the node table.
        let (out, incoming) = match self.nodes.get_pair_mut(source.key(), target.key()) {
            Ok(SlotPairMut::One(node)) => {
                let [out, incoming] = &mut node.head;
                (out, incoming)
            }
            Ok(SlotPairMut::Two(a, b)) => (&mut a.head[0], &mut b.head[1]),
            Err(MissingKey::First) => {
                return Err(LinkError::new(LinkErrorKind::InvalidSource, weight));
            }
            Err(MissingKey::Second) => {
                return Err(LinkError::new(LinkErrorKind::InvalidTarget, weight));
            }
        };
        let heads = [*out, *incoming];
        let nodes = [source, target];
        for (role, head) in heads.into_iter().enumerate() {
            debug_assert!(head.is_none_or(|id| {
                self.edges
                    .get(id.key())
                    .is_some_and(|e| e.nodes[role] == nodes[role] && e.links[role].prev.is_none())
            }));
        }
        let record = EdgeRecord {
            weight,
            nodes,
            links: heads.map(|next| Links { prev: None, next }),
        };
        let key = self
            .edges
            .try_insert_with_policy(record, policy)
            .map_err(|error| {
                LinkError::new(
                    LinkErrorKind::Reserve(error.error()),
                    error.into_value().weight,
                )
            })?;
        let id = EdgeId::from_key(key);
        // Only the touching field of each prior edge is updated: a previous
        // loop can be both heads. No allocation or user callback follows issue.
        for (role, head) in heads.into_iter().enumerate() {
            if let Some(head) = head {
                self.edges
                    .get_mut(head.key())
                    .expect("node head is live")
                    .links[role]
                    .prev = Some(id);
            }
        }
        *out = Some(id);
        *incoming = Some(id);
        Ok(id)
    }

    /// Finds a live node's weight.
    pub fn node(&self, id: NodeId<Tag>) -> Option<&N> {
        Some(&self.nodes.get(id.key())?.weight)
    }

    /// Mutably borrows only the weight, not the topology.
    pub fn node_weight_mut(&mut self, id: NodeId<Tag>) -> Option<&mut N> {
        Some(&mut self.nodes.get_mut(id.key())?.weight)
    }

    /// Finds a live edge's weight.
    pub fn edge(&self, id: EdgeId<Tag>) -> Option<&E> {
        Some(&self.edges.get(id.key())?.weight)
    }

    /// Mutably borrows only the edge weight.
    pub fn edge_weight_mut(&mut self, id: EdgeId<Tag>) -> Option<&mut E> {
        Some(&mut self.edges.get_mut(id.key())?.weight)
    }

    /// Returns endpoints in their stored roles, including for undirected edges.
    pub fn endpoints(&self, id: EdgeId<Tag>) -> Option<[NodeId<Tag>; 2]> {
        Some(self.edges.get(id.key())?.nodes)
    }

    /// Walks live nodes in unspecified order, skipping empty historical slots.
    pub fn nodes(
        &self,
    ) -> impl FusedIterator<Item = (NodeId<Tag>, &N)> + DoubleEndedIterator + ExactSizeIterator + '_
    {
        self.nodes
            .iter()
            .map(|(key, record)| (NodeId::from_key(key), &record.weight))
    }

    /// Walks live edges in unspecified order, skipping empty historical slots.
    pub fn edges(
        &self,
    ) -> impl FusedIterator<Item = EdgeRef<'_, E, Tag>> + DoubleEndedIterator + ExactSizeIterator + '_
    {
        self.edges
            .iter()
            .map(|(key, record)| record.view(EdgeId::from_key(key)))
    }

    /// Visits each physical incident edge once, including loops. Missing nodes return None.
    pub fn incident_edges(&self, node: NodeId<Tag>) -> Option<Edges<'_, E, AE, Tag>> {
        self.local_edges(node, Sides::Both)
    }

    /// Visits all matching parallel edges. Both endpoint keys must be live.
    pub fn edges_between(
        &self,
        a: NodeId<Tag>,
        b: NodeId<Tag>,
    ) -> Option<impl FusedIterator<Item = EdgeRef<'_, E, Tag>> + '_> {
        self.nodes.get(b.key())?;
        let sides = if D::DIRECTED { Sides::Out } else { Sides::Both };
        Some(
            self.local_edges(a, sides)?
                .filter(move |edge| edge.other(a) == Some(b)),
        )
    }

    /// Unlinks a live edge in O(1) without allocation, returning its single owned weight.
    pub fn unlink(&mut self, id: EdgeId<Tag>) -> Option<E> {
        let edge = self.edges.get(id.key())?;
        let nodes = edge.nodes;
        let links = edge.links.each_ref().map(|part| Links {
            prev: part.prev,
            next: part.next,
        });
        debug_assert!(
            links
                .iter()
                .enumerate()
                .all(|(role, part)| { self.link_matches(id, nodes[role], role, part) })
        );
        for (role, part) in links.into_iter().enumerate() {
            self.detach_side(nodes[role], role, part);
        }
        Some(
            self.edges
                .remove(id.key())
                .expect("unlinked edge remains live")
                .weight,
        )
    }

    /// Takes an isolated live node without allocating; otherwise leaves the graph unchanged.
    pub fn take_isolated_node(&mut self, node: NodeId<Tag>) -> Result<N, TakeNodeError> {
        let record = self
            .nodes
            .get(node.key())
            .ok_or(TakeNodeError::InvalidNode)?;
        if record.head.iter().any(Option::is_some) {
            return Err(TakeNodeError::HasEdges);
        }
        Ok(self.take_node(node))
    }

    /// Moves a live node and each incident edge's weight out of the graph.
    ///
    /// The output's existing prefix stays before the appended edges. Refusal preserves the
    /// graph and output, including both table grants and the output's grant.
    pub fn try_extract_node_into<B: Release>(
        &mut self,
        node: NodeId<Tag>,
        removed: &mut RemovedEdges<E, B, Tag>,
    ) -> Result<N, ExtractNodeError> {
        let count = self
            .incident_edges(node)
            .ok_or(ExtractNodeError::InvalidNode)?
            .count();
        removed
            .try_reserve(count)
            .map_err(ExtractNodeError::Reserve)?;
        Ok(self.extract_reserved(node, removed))
    }

    fn extract_reserved<B: Release>(
        &mut self,
        node: NodeId<Tag>,
        removed: &mut RemovedEdges<E, B, Tag>,
    ) -> N {
        for role in 0..2 {
            while let Some(id) = self.nodes.get(node.key()).expect("live node").head[role] {
                let weight = self.unlink(id).expect("incident edge is live");
                assert!(
                    removed.try_push_reserved((id, weight)).is_ok(),
                    "reserved output"
                );
            }
        }
        self.take_node(node)
    }

    fn take_node(&mut self, node: NodeId<Tag>) -> N {
        self.nodes
            .remove(node.key())
            .expect("isolated node is live")
            .weight
    }

    fn link_matches(
        &self,
        id: EdgeId<Tag>,
        node: NodeId<Tag>,
        role: usize,
        link: &Links<Tag>,
    ) -> bool {
        let incoming = match link.prev {
            Some(prior) => self
                .edges
                .get(prior.key())
                .is_some_and(|edge| edge.nodes[role] == node && edge.links[role].next == Some(id)),
            None => self
                .nodes
                .get(node.key())
                .is_some_and(|node| node.head[role] == Some(id)),
        };
        incoming
            && link.next.is_none_or(|next| {
                self.edges.get(next.key()).is_some_and(|edge| {
                    edge.nodes[role] == node && edge.links[role].prev == Some(id)
                })
            })
    }

    fn detach_side(&mut self, node: NodeId<Tag>, role: usize, link: Links<Tag>) {
        if let Some(prev) = link.prev {
            self.edges
                .get_mut(prev.key())
                .expect("live predecessor")
                .links[role]
                .next = link.next;
        } else {
            self.nodes.get_mut(node.key()).expect("live endpoint").head[role] = link.next;
        }
        if let Some(next) = link.next {
            self.edges
                .get_mut(next.key())
                .expect("live successor")
                .links[role]
                .prev = link.prev;
        }
    }

    fn local_edges(&self, node: NodeId<Tag>, sides: Sides) -> Option<Edges<'_, E, AE, Tag>> {
        Some(Edges {
            edges: &self.edges,
            cursor: Cursor::new(node, self.nodes.get(node.key())?.head, sides),
        })
    }

    pub(super) fn slot_span(&self) -> usize {
        self.nodes.issued_slot_span()
    }

    // An eager traversal knows the role of every link. Preserve the order of the
    // resumable cursor without reconstructing the opposite endpoint on every step.
    #[inline]
    pub(super) fn for_each_neighbor(&self, node: NodeId<Tag>, mut visit: impl FnMut(NodeId<Tag>)) {
        let heads = self
            .nodes
            .get(node.key())
            .expect("discovered node is live")
            .head;
        let mut out = heads[0];
        while let Some(id) = out {
            let edge = self.edges.get(id.key()).expect("outgoing edge is live");
            out = edge.links[0].next;
            visit(edge.nodes[1]);
        }
        if !D::DIRECTED {
            let mut incoming = heads[1];
            while let Some(id) = incoming {
                let edge = self.edges.get(id.key()).expect("incoming edge is live");
                incoming = edge.links[1].next;
                // A physical loop belongs to both lists and was already visited above.
                if edge.nodes[0] != node {
                    visit(edge.nodes[0]);
                }
            }
        }
    }

    pub(super) fn neighbor_cursor(&self, node: NodeId<Tag>) -> Option<Cursor<Tag>> {
        let sides = if D::DIRECTED { Sides::Out } else { Sides::Both };
        Some(Cursor::new(node, self.nodes.get(node.key())?.head, sides))
    }

    pub(super) fn next_neighbor(&self, cursor: &mut Cursor<Tag>) -> Option<NodeId<Tag>> {
        let (_, record) = cursor.advance(&self.edges)?;
        Some(record.other(cursor.start))
    }
}

impl<N, E, AN: Release, AE: Release, Tag> Graph<N, E, AN, AE, Directed, Tag> {
    /// Visits outgoing edges, including an outgoing occurrence of each loop.
    pub fn out_edges(&self, node: NodeId<Tag>) -> Option<Edges<'_, E, AE, Tag>> {
        self.local_edges(node, Sides::Out)
    }

    /// Visits incoming edges, including an incoming occurrence of each loop.
    pub fn in_edges(&self, node: NodeId<Tag>) -> Option<Edges<'_, E, AE, Tag>> {
        self.local_edges(node, Sides::In)
    }

    /// Counts outgoing edges by walking that endpoint list.
    pub fn outgoing_count(&self, node: NodeId<Tag>) -> Option<usize> {
        Some(self.out_edges(node)?.count())
    }

    /// Counts incoming edges by walking that endpoint list.
    pub fn incoming_count(&self, node: NodeId<Tag>) -> Option<usize> {
        Some(self.in_edges(node)?.count())
    }

    /// Starts breadth-first traversal along outgoing edges; successful iteration does not allocate.
    pub fn try_bfs_out<'a, V: Release, Q: Release>(
        &'a self,
        start: NodeId<Tag>,
        scratch: &'a mut BfsScratch<V, Q, Tag>,
    ) -> Result<Bfs<'a, Self, V, Q, Tag>, TraversalError> {
        Bfs::start(self, start, scratch)
    }

    /// Starts preorder depth-first traversal along outgoing edges.
    pub fn try_dfs_out<'a, V: Release, Q: Release>(
        &'a self,
        start: NodeId<Tag>,
        scratch: &'a mut DfsScratch<V, Q, Tag>,
    ) -> Result<Dfs<'a, Self, V, Q, Tag>, TraversalError> {
        Dfs::start(self, start, scratch)
    }
}

impl<N, E, AN: Release, AE: Release, Tag> Graph<N, E, AN, AE, Undirected, Tag> {
    /// Iterates over neighbors with multiplicity; a loop produces the start node once.
    pub fn neighbors(
        &self,
        node: NodeId<Tag>,
    ) -> Option<impl FusedIterator<Item = NodeId<Tag>> + '_> {
        Some(
            self.incident_edges(node)?
                .filter_map(move |edge| edge.other(node)),
        )
    }

    /// Counts endpoint incidences; each loop contributes two to the degree.
    pub fn undirected_degree(&self, node: NodeId<Tag>) -> Option<u64> {
        Some(
            self.incident_edges(node)?
                .map(|edge| if edge.nodes[0] == edge.nodes[1] { 2 } else { 1 })
                .sum(),
        )
    }

    /// Begins a breadth-first traversal without a hidden global allocator.
    pub fn try_bfs<'a, V: Release, Q: Release>(
        &'a self,
        start: NodeId<Tag>,
        scratch: &'a mut BfsScratch<V, Q, Tag>,
    ) -> Result<Bfs<'a, Self, V, Q, Tag>, TraversalError> {
        Bfs::start(self, start, scratch)
    }

    /// Begins a preorder depth-first traversal without a hidden global allocator.
    pub fn try_dfs<'a, V: Release, Q: Release>(
        &'a self,
        start: NodeId<Tag>,
        scratch: &'a mut DfsScratch<V, Q, Tag>,
    ) -> Result<Dfs<'a, Self, V, Q, Tag>, TraversalError> {
        Dfs::start(self, start, scratch)
    }
}

fn storage_stats<T, A: Release, Tag>(slots: &SlotMap<T, A, SlotKey<Tag>>) -> StorageStats {
    StorageStats {
        live: slots.len(),
        issued_slots: slots.issued_slot_span(),
        usable_slots: slots.usable_slot_capacity(),
        insertion_headroom: slots.insertion_headroom(),
        requested_bytes: slots.requested_bytes(),
        granted_bytes: slots.granted_bytes(),
    }
}

impl<'a, E, Tag> EdgeRef<'a, E, Tag> {
    /// Returns the edge's stable key.
    pub const fn id(&self) -> EdgeId<Tag> {
        self.id
    }

    /// Returns the stored endpoint pair.
    pub const fn endpoints(&self) -> [NodeId<Tag>; 2] {
        self.nodes
    }

    /// Borrows the edge weight.
    pub const fn weight(&self) -> &'a E {
        self.weight
    }

    /// Obtains the opposite endpoint, or None if neither matches.
    /// A loop's opposite endpoint is the same node.
    pub fn other(&self, node: NodeId<Tag>) -> Option<NodeId<Tag>> {
        if self.nodes[0] == node {
            Some(self.nodes[1])
        } else if self.nodes[1] == node {
            Some(self.nodes[0])
        } else {
            None
        }
    }
}

impl<'a, E, AE: Release, Tag> Iterator for Edges<'a, E, AE, Tag> {
    type Item = EdgeRef<'a, E, Tag>;

    fn next(&mut self) -> Option<Self::Item> {
        let (id, record) = self.cursor.advance(self.edges)?;
        Some(record.view(id))
    }
}

impl<E, AE: Release, Tag> FusedIterator for Edges<'_, E, AE, Tag> {}

impl<E, Tag> EdgeRecord<E, Tag> {
    const fn view(&self, id: EdgeId<Tag>) -> EdgeRef<'_, E, Tag> {
        EdgeRef {
            id,
            nodes: self.nodes,
            weight: &self.weight,
        }
    }

    fn other(&self, start: NodeId<Tag>) -> NodeId<Tag> {
        if self.nodes[0] == start {
            self.nodes[1]
        } else {
            self.nodes[0]
        }
    }
}

impl<Tag> Cursor<Tag> {
    const fn new(start: NodeId<Tag>, heads: [Option<EdgeId<Tag>>; 2], sides: Sides) -> Self {
        let next = match sides {
            Sides::Out => [heads[0], None],
            Sides::In => [None, heads[1]],
            Sides::Both => heads,
        };
        Self {
            start,
            next,
            skip_incoming_loop: matches!(sides, Sides::Both),
        }
    }

    fn advance<'a, E, AE: Release>(
        &mut self,
        edges: &'a SlotMap<EdgeRecord<E, Tag>, AE, SlotKey<EdgeTag<Tag>>>,
    ) -> Option<(EdgeId<Tag>, &'a EdgeRecord<E, Tag>)> {
        for (role, next) in self.next.iter_mut().enumerate() {
            while let Some(id) = *next {
                let record = edges.get(id.key()).expect("adjacency key is live");
                *next = record.links[role].next;
                if role == 0 || !self.skip_incoming_loop || record.nodes[0] != self.start {
                    return Some((id, record));
                }
            }
        }
        None
    }
}
