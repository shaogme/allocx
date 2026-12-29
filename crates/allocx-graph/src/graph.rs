mod frames;

pub use self::frames::{Directed, Direction, Undirected};

#[cfg(feature = "serde")]
use crate::{GraphSnapshot, SnapshotRef, SnapshotScratch};

use core::{
    fmt::{self, Debug, Formatter},
    iter::FusedIterator,
    marker::PhantomData,
    slice,
};

use crate::{Bfs, BfsWorkspace, Dfs, DfsWorkspace, TraversalError, VisitSet};

use allocx_core::{PushError, Release, ReserveError, typed::ReservePolicy};
use allocx_slotmap::{DefaultTag, MissingKey, SlotKey, SlotMap, SlotPairMut};
use allocx_vec::Vec;

use super::{
    graph_views::{EdgeMut, EdgeRef, RemovedEdge},
    interface::{
        EdgeId, EdgeTag, ExtractNodeError, LinkError, LinkErrorKind, NodeId, NodeTag, TakeNodeError,
    },
};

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

/// A graph with directed edges.
pub type DiGraph<N, E, AN, AE, Tag = DefaultTag> = Graph<N, E, AN, AE, Directed, Tag>;
/// A graph with undirected edges.
pub type UnGraph<N, E, AN, AE, Tag = DefaultTag> = Graph<N, E, AN, AE, Undirected, Tag>;
/// Caller-owned output for `try_extract_node_into`, containing invalidated IDs and moved weights.
pub type RemovedEdges<E, A, Tag = DefaultTag> = Vec<(EdgeId<Tag>, E), A>;
/// Caller-owned, allocator-selected buffer for historical edges with endpoints.
pub type RemovedEdgeRecords<E, A, Tag = DefaultTag> = Vec<RemovedEdge<E, Tag>, A>;

/// An allocation-free iterator over edges incident to a node.
pub struct Edges<'a, E, AE: Release, Tag = DefaultTag> {
    edges: &'a SlotMap<EdgeRecord<E, Tag>, AE, SlotKey<EdgeTag<Tag>>>,
    cursor: Cursor<Tag>,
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
    pub fn add_node_or_panic(&mut self, weight: N) -> NodeId<Tag> {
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

    /// Mutably visits weights without allowing topology or keys to change.
    pub fn nodes_mut(
        &mut self,
    ) -> impl FusedIterator<Item = (NodeId<Tag>, &mut N)> + DoubleEndedIterator + ExactSizeIterator + '_
    {
        self.nodes
            .iter_mut()
            .map(|(key, record)| (NodeId::from_key(key), &mut record.weight))
    }

    /// Visits every live edge once. Only its weight is mutable.
    pub fn edges_mut(
        &mut self,
    ) -> impl FusedIterator<Item = EdgeMut<'_, E, Tag>> + DoubleEndedIterator + ExactSizeIterator + '_
    {
        self.edges.iter_mut().map(|(key, record)| {
            EdgeMut::new(EdgeId::from_key(key), record.nodes, &mut record.weight)
        })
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
        let target = self.nodes.get(b.key())?;
        let sides = if D::DIRECTED { Sides::Out } else { Sides::Both };
        let mut edges = self.local_edges(a, sides)?;
        if target.head[1].is_none() && (D::DIRECTED || target.head[0].is_none()) {
            edges.cursor.next = [None; 2];
        }
        Some(edges.filter(move |edge| {
            if D::DIRECTED {
                edge.endpoints()[1] == b
            } else {
                edge.incident_neighbor(a) == b
            }
        }))
    }

    /// Unlinks a live edge in O(1) without allocation, returning its single owned weight.
    pub fn unlink(&mut self, id: EdgeId<Tag>) -> Option<E> {
        self.unlink_as(id, |record| record.weight)
    }

    // The output projection is private and static: the ordinary unlink does not
    // return the link fields or the endpoint pair across a function boundary.
    fn unlink_as<T>(
        &mut self,
        id: EdgeId<Tag>,
        project: impl FnOnce(EdgeRecord<E, Tag>) -> T,
    ) -> Option<T> {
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
        Some(project(
            self.edges
                .remove(id.key())
                .expect("unlinked edge remains live"),
        ))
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
        self.try_extract_node_into_with_policy(node, removed, ReservePolicy::grow())
    }

    /// As [`Self::try_extract_node_into`], with an explicit output reservation policy.
    pub fn try_extract_node_into_with_policy<B: Release>(
        &mut self,
        node: NodeId<Tag>,
        removed: &mut RemovedEdges<E, B, Tag>,
        policy: ReservePolicy,
    ) -> Result<N, ExtractNodeError> {
        self.extract_into(node, removed, policy, |edge| (edge.id, edge.weight))
    }

    /// Transfers each incident edge with its historical key, original endpoints and weight.
    /// The existing output prefix and both graph tables are unchanged on refusal.
    pub fn try_extract_node_records_into_with_policy<B: Release>(
        &mut self,
        node: NodeId<Tag>,
        removed: &mut RemovedEdgeRecords<E, B, Tag>,
        policy: ReservePolicy,
    ) -> Result<N, ExtractNodeError> {
        self.extract_into(node, removed, policy, |edge| edge)
    }

    fn extract_into<T, B: Release>(
        &mut self,
        node: NodeId<Tag>,
        removed: &mut Vec<T, B>,
        policy: ReservePolicy,
        convert: impl Fn(RemovedEdge<E, Tag>) -> T,
    ) -> Result<N, ExtractNodeError> {
        let count = self
            .incident_edges(node)
            .ok_or(ExtractNodeError::InvalidNode)?
            .count();
        removed
            .try_reserve_with(count, policy)
            .map_err(ExtractNodeError::Reserve)?;
        Ok(self.extract_reserved(node, removed, convert))
    }

    fn extract_reserved<T, B: Release>(
        &mut self,
        node: NodeId<Tag>,
        removed: &mut Vec<T, B>,
        convert: impl Fn(RemovedEdge<E, Tag>) -> T,
    ) -> N {
        // Both conversions are internal, infallible moves with no client callbacks.
        self.drain_node(node, |edge| {
            assert!(
                removed.try_push_reserved(convert(edge)).is_ok(),
                "reserved output"
            );
        })
    }

    /// Removes a node without allocating, dropping its incident weights and returning its value.
    /// On a weight destructor panic, the current and earlier edges have already been unlinked;
    /// the node and any remaining edges are still live.
    pub fn remove_node(&mut self, node: NodeId<Tag>) -> Option<N> {
        self.nodes.get(node.key())?;
        Some(self.drain_node(node, drop))
    }

    fn drain_node(&mut self, node: NodeId<Tag>, mut accept: impl FnMut(RemovedEdge<E, Tag>)) -> N {
        for role in 0..2 {
            while let Some(id) = self.nodes.get(node.key()).expect("live node").head[role] {
                let removed = self
                    .unlink_as(id, |edge| RemovedEdge {
                        id,
                        endpoints: edge.nodes,
                        weight: edge.weight,
                    })
                    .expect("incident edge is live");
                accept(removed);
            }
        }
        self.take_node(node)
    }

    /// Removes edges without allocation and retains both table grants and all live node keys.
    /// A destructor can interrupt this O(issued edge slots) scan only between complete unlinks.
    pub fn clear_edges(&mut self) {
        for slot in 0..self.edges.issued_slot_span() {
            if self.edges.is_empty() {
                break;
            }
            if let Some((key, _)) = self.edges.entry_at_slot(slot) {
                drop(
                    self.unlink(EdgeId::from_key(key))
                        .expect("current live slot"),
                );
            }
        }
    }

    /// Clears edges before nodes, retaining both tables and their key generation histories.
    /// On unwind, retained nodes never refer to an edge which has already been removed.
    pub fn clear(&mut self) {
        self.clear_edges();
        self.nodes.clear();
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

    /// Starts breadth-first traversal (directed: outgoing; undirected: both roles).
    /// Dense scratch uses O(slot span) bits plus O(live nodes) queue entries.
    /// Sparse scratch uses O(live nodes) entries and O(log(live nodes)) mark lookup.
    /// No allocation occurs while advancing. A stale start leaves scratch untouched.
    pub fn try_bfs<'a, S: VisitSet<Tag>, Q: Release>(
        &'a self,
        start: NodeId<Tag>,
        scratch: &'a mut BfsWorkspace<S, Q, Tag>,
    ) -> Result<Bfs<'a, Self, S, Q, Tag>, TraversalError> {
        self.try_bfs_many(slice::from_ref(&start), scratch)
    }

    /// Starts all distinct roots together in slice order (distance zero).
    /// All roots are validated before a new round clears any working storage.
    pub fn try_bfs_many<'a, S: VisitSet<Tag>, Q: Release>(
        &'a self,
        starts: &[NodeId<Tag>],
        scratch: &'a mut BfsWorkspace<S, Q, Tag>,
    ) -> Result<Bfs<'a, Self, S, Q, Tag>, TraversalError> {
        Bfs::start(self, starts, scratch)
    }

    /// Starts recursive-order DFS along outgoing edges, or along all undirected edges.
    /// Dense scratch uses O(slot span) bits plus O(live nodes) frames; sparse scratch
    /// uses O(live nodes) memory and logarithmic mark lookup. Stepping never allocates.
    pub fn try_dfs<'a, S: VisitSet<Tag>, Q: Release>(
        &'a self,
        start: NodeId<Tag>,
        scratch: &'a mut DfsWorkspace<S, Q, Tag, D>,
    ) -> Result<Dfs<'a, Self, S, Q, Tag, D>, TraversalError> {
        self.validate_sources(slice::from_ref(&start))?;
        Dfs::start_one(self, start, scratch)
    }

    /// Starts a sequence of DFS roots; later roots do not preempt or pre-mark
    /// members of the current component. The original root slice is borrowed, not copied.
    pub fn try_dfs_many<'a, S: VisitSet<Tag>, Q: Release>(
        &'a self,
        starts: &'a [NodeId<Tag>],
        scratch: &'a mut DfsWorkspace<S, Q, Tag, D>,
    ) -> Result<Dfs<'a, Self, S, Q, Tag, D>, TraversalError> {
        self.validate_sources(starts)?;
        Dfs::start_many(self, starts, scratch)
    }

    pub(super) fn validate_sources(&self, starts: &[NodeId<Tag>]) -> Result<(), TraversalError> {
        if starts.iter().any(|&id| self.node(id).is_none()) {
            return Err(TraversalError::InvalidStart);
        }
        Ok(())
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

    pub(super) fn dfs_frame(&self, node: NodeId<Tag>) -> D::Frame<Tag> {
        D::frame(
            node,
            self.nodes
                .get(node.key())
                .expect("discovered node is live")
                .head,
        )
    }

    #[inline]
    pub(super) fn dfs_step(&self, frame: &mut D::Frame<Tag>) -> Option<NodeId<Tag>> {
        D::step(frame, |id, role| {
            let edge = self.edges.get(id.key()).expect("adjacency key is live");
            (edge.links[role].next, edge.nodes[1 - role])
        })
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
}

impl<N, E, AN: Release, AE: Release, Tag> Graph<N, E, AN, AE, Undirected, Tag> {
    /// Iterates over neighbors with multiplicity; a loop produces the start node once.
    pub fn neighbors(
        &self,
        node: NodeId<Tag>,
    ) -> Option<impl FusedIterator<Item = NodeId<Tag>> + '_> {
        Some(
            self.incident_edges(node)?
                .map(move |edge| edge.incident_neighbor(node)),
        )
    }

    /// Counts endpoint incidences; each loop contributes two to the degree.
    /// Uses u64 because up to two incidences per u32-indexed edge may exceed a
    /// 32-bit usize. Runs in O(incident edges), without maintaining a counter.
    pub fn undirected_degree(&self, node: NodeId<Tag>) -> Option<u64> {
        Some(
            self.incident_edges(node)?
                .map(|edge| {
                    if edge.endpoints()[0] == edge.endpoints()[1] {
                        2
                    } else {
                        1
                    }
                })
                .sum(),
        )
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

impl<E, AE: Release, Tag> Clone for Edges<'_, E, AE, Tag> {
    fn clone(&self) -> Self {
        Self {
            edges: self.edges,
            cursor: self.cursor,
        }
    }
}

impl<E, AE: Release, Tag> Debug for Edges<'_, E, AE, Tag> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Edges")
            .field("start", &self.cursor.start)
            .field("next", &self.cursor.next)
            .field("skip_incoming_loop", &self.cursor.skip_incoming_loop)
            .finish_non_exhaustive()
    }
}

impl<Tag> Copy for Cursor<Tag> {}

impl<Tag> Clone for Cursor<Tag> {
    fn clone(&self) -> Self {
        *self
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
        EdgeRef::new(id, self.nodes, &self.weight)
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
