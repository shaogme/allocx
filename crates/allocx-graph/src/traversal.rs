mod visits;

pub use self::visits::{SparseVisits, VisitSet};

use core::{iter::FusedIterator, marker::PhantomData, slice};

use allocx_bitvec::BitVec;
use allocx_core::{Release, typed::ReservePolicy};
use allocx_slotmap::DefaultTag;
use allocx_vec::Vec;

use crate::{Directed, Direction, Graph, NodeId, TraversalError};

struct Scratch<T, S, Q: Release> {
    visits: S,
    frontier: Vec<T, Q>,
}

/// A caller-owned visit set and breadth-first queue.
pub struct BfsWorkspace<S, Q: Release, Tag> {
    scratch: Scratch<NodeId<Tag>, S, Q>,
}

/// A caller-owned visit set and depth-first stack, using the chosen direction's frames.
pub struct DfsWorkspace<S, Q: Release, Tag, D: Direction> {
    scratch: Scratch<D::Frame<Tag>, S, Q>,
    direction: PhantomData<D>,
}

/// Dense visits cover the historical slot span in bits; the queue holds at most V keys.
pub type BfsScratch<V, Q, Tag = DefaultTag> = BfsWorkspace<BitVec<V>, Q, Tag>;
/// Sparse visits hold one sorted key/mark entry per live node, regardless of span.
pub type SparseBfsScratch<V, Q, Tag = DefaultTag> = BfsWorkspace<SparseVisits<V, Tag>, Q, Tag>;
/// Dense visits and a stack of direction-specific resumable frames.
/// An explicitly annotated undirected scratch uses
/// `DfsScratch<V, Q, Tag, Undirected>`; construction in an inferred context
/// picks the graph's direction. Scratch contents never bind a graph until a walk starts.
pub type DfsScratch<V, Q, Tag = DefaultTag, D = Directed> = DfsWorkspace<BitVec<V>, Q, Tag, D>;
/// Sparse visits and a stack of direction-specific resumable frames.
pub type SparseDfsScratch<V, Q, Tag = DefaultTag, D = Directed> =
    DfsWorkspace<SparseVisits<V, Tag>, Q, Tag, D>;

/// Exact requests and authorized bytes, not physical memory retained by the OS.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScratchStats {
    /// Current visit set request.
    pub visited_requested_bytes: usize,
    /// Accessible visit set bytes.
    pub visited_granted_bytes: usize,
    /// Current frontier request.
    pub frontier_requested_bytes: usize,
    /// Accessible frontier bytes.
    pub frontier_granted_bytes: usize,
}

macro_rules! workspace_impl {
    ($workspace:ident $(, $d:ident : $bound:ident)?) => {
        impl<V: Release, Q: Release, $($d: $bound)?> $workspace<BitVec<V>, Q, DefaultTag $(, $d)?> {
            /// Constructs an empty dense workspace in two explicit allocation domains.
            pub fn with_allocators(visited: V, frontier: Q) -> Self {
                Self::with_tag_and_allocators(visited, frontier)
            }
        }

        impl<V: Release, Q: Release, Tag, $($d: $bound)?> $workspace<BitVec<V>, Q, Tag $(, $d)?> {
            /// Constructs dense working storage for a statically tagged graph.
            pub fn with_tag_and_allocators(visited: V, frontier: Q) -> Self {
                Self::new(BitVec::new_in(visited), frontier)
            }
        }

        impl<V: Release, Q: Release, $($d: $bound)?> $workspace<SparseVisits<V, DefaultTag>, Q, DefaultTag $(, $d)?> {
            /// Constructs an empty sparse workspace in two explicit allocation domains.
            pub fn with_allocators(visited: V, frontier: Q) -> Self {
                Self::with_tag_and_allocators(visited, frontier)
            }
        }

        impl<V: Release, Q: Release, Tag, $($d: $bound)?> $workspace<SparseVisits<V, Tag>, Q, Tag $(, $d)?> {
            /// Constructs sparse working storage for a statically tagged graph.
            pub fn with_tag_and_allocators(visited: V, frontier: Q) -> Self {
                Self::new(SparseVisits::new(visited), frontier)
            }
        }

        impl<S: VisitSet<Tag>, Q: Release, Tag, $($d: $bound)?> $workspace<S, Q, Tag $(, $d)?> {
            /// Reports the two domains separately.
            pub fn storage(&self) -> ScratchStats {
                self.scratch.storage::<Tag>()
            }

            /// Drops the logical marks and frontier, retaining their capacities.
            pub fn clear(&mut self) {
                self.scratch.visits.clear_marks();
                self.scratch.frontier.clear();
            }

            /// Requests total capacity for a span and live count, not additional items.
            /// A later refusal does not undo an earlier successful reservation.
            pub fn try_reserve(&mut self, span: usize, live: usize) -> Result<(), TraversalError> {
                self.scratch.visits.reserve_marks(span, live).map_err(TraversalError::Visited)?;
                self.scratch.reserve_frontier(live)
            }

            /// Shrinks each ticket to fit its live contents. Call clear first to release both.
            /// Failure in the second domain does not roll back the first.
            pub fn try_shrink_to_fit(&mut self) -> Result<(), TraversalError> {
                self.scratch.visits.shrink().map_err(TraversalError::Visited)?;
                self.scratch.frontier.try_shrink_exact().map_err(TraversalError::Frontier)
            }
        }
    }
}

workspace_impl!(BfsWorkspace);
workspace_impl!(DfsWorkspace, D: Direction);

impl<S, Q: Release, Tag> BfsWorkspace<S, Q, Tag> {
    fn new(visits: S, frontier: Q) -> Self {
        Self {
            scratch: Scratch::new(visits, frontier),
        }
    }
}

impl<S, Q: Release, Tag, D: Direction> DfsWorkspace<S, Q, Tag, D> {
    fn new(visits: S, frontier: Q) -> Self {
        Self {
            scratch: Scratch::new(visits, frontier),
            direction: PhantomData,
        }
    }
}

impl<T, S, Q: Release> Scratch<T, S, Q> {
    fn new(visits: S, frontier: Q) -> Self {
        Self {
            visits,
            frontier: Vec::new_in(frontier),
        }
    }

    fn reserve_frontier(&mut self, live: usize) -> Result<(), TraversalError> {
        self.frontier
            .try_reserve_with(
                live.saturating_sub(self.frontier.len()),
                ReservePolicy::known(),
            )
            .map_err(TraversalError::Frontier)
    }

    fn prepare<N, E, AN: Release, AE: Release, D: Direction, Tag>(
        &mut self,
        graph: &Graph<N, E, AN, AE, D, Tag>,
    ) -> Result<(), TraversalError>
    where
        S: VisitSet<Tag>,
    {
        self.frontier.clear();
        self.visits
            .prepare_marks(graph.slot_span(), graph.nodes().map(|(id, _)| id))
            .map_err(TraversalError::Visited)?;
        self.reserve_frontier(graph.node_count())
    }

    fn push(&mut self, entry: T) {
        assert!(
            self.frontier.try_push_reserved(entry).is_ok(),
            "one entry per live node"
        );
    }

    fn storage<Tag>(&self) -> ScratchStats
    where
        S: VisitSet<Tag>,
    {
        let (visited_requested_bytes, visited_granted_bytes) = self.visits.bytes();
        ScratchStats {
            visited_requested_bytes,
            visited_granted_bytes,
            frontier_requested_bytes: self.frontier.requested_bytes(),
            frontier_granted_bytes: self.frontier.granted_bytes(),
        }
    }
}

/// A frozen traversal whose frontier and discovered set remain intact between segments.
/// A segment iterator cannot be restarted after yielding None; consume it into this
/// session and obtain a fresh iterator instead. A dropped session does not own graph data.
///
/// ```compile_fail,E0502
/// use allocx_core::Release;
/// use allocx_graph::{BfsScratch, DiGraph, NodeId};
/// fn edit<A: Release>(g: &mut DiGraph<(), (), &A, &A>, a: NodeId, alloc: &A) {
///     let mut storage = BfsScratch::with_allocators(alloc, alloc);
///     let walk = g.try_bfs(a, &mut storage).unwrap().into_session();
///     g.try_add_node(()).unwrap();
///     let _ = walk.resume().count();
/// }
/// ```
pub struct WalkSession<W> {
    walk: W,
}

/// Breadth-first iterator over an immutable graph and an exclusively borrowed workspace.
pub struct Bfs<'a, G, S, Q: Release, Tag> {
    graph: &'a G,
    scratch: &'a mut BfsWorkspace<S, Q, Tag>,
    read: usize,
}

struct PrimedRoot<Tag, F> {
    node: NodeId<Tag>,
    frame: F,
}

enum Sources<'a, Tag, F> {
    Single(Option<PrimedRoot<Tag, F>>),
    Many(slice::Iter<'a, NodeId<Tag>>),
}

/// Preorder depth-first iterator. The next root is marked only after the previous
/// root's component finishes; the output is equivalent to recursive DFS.
pub struct Dfs<'a, G, S, Q: Release, Tag, D: Direction> {
    graph: &'a G,
    scratch: &'a mut DfsWorkspace<S, Q, Tag, D>,
    sources: Sources<'a, Tag, D::Frame<Tag>>,
}

impl<W> WalkSession<W> {
    /// Resumes an incomplete segment without losing its next item, or starts a
    /// freshly seeded segment. Returning the iterator consumes the session handle.
    pub fn resume(self) -> W {
        self.walk
    }
}

impl<Tag, F> Sources<'_, Tag, F> {
    fn is_empty(&self) -> bool {
        match self {
            Self::Single(root) => root.is_none(),
            Self::Many(roots) => roots.as_slice().is_empty(),
        }
    }
}

impl<'a, N, E, AN: Release, AE: Release, D: Direction, Tag, S: VisitSet<Tag>, Q: Release>
    Bfs<'a, Graph<N, E, AN, AE, D, Tag>, S, Q, Tag>
{
    pub(super) fn start(
        graph: &'a Graph<N, E, AN, AE, D, Tag>,
        starts: &[NodeId<Tag>],
        scratch: &'a mut BfsWorkspace<S, Q, Tag>,
    ) -> Result<Self, TraversalError> {
        graph.validate_sources(starts)?;
        scratch.scratch.prepare(graph)?;
        let mut walk = Bfs {
            graph,
            scratch,
            read: 0,
        };
        walk.seed(starts);
        Ok(walk)
    }

    fn seed(&mut self, starts: &[NodeId<Tag>]) {
        let work = &mut self.scratch.scratch;
        for &id in starts {
            if work.visits.mark(id) {
                work.push(id);
            }
        }
    }

    /// Returns discovery (not necessarily delivery); invalid keys return None.
    pub fn is_visited(&self, id: NodeId<Tag>) -> Option<bool> {
        self.graph
            .node(id)
            .map(|_| self.scratch.scratch.visits.marked(id))
    }

    /// Keeps this precise graph borrow, all marks and the pending queue.
    pub fn into_session(self) -> WalkSession<Self> {
        WalkSession { walk: self }
    }
}

impl<N, E, AN: Release, AE: Release, D: Direction, Tag, S: VisitSet<Tag>, Q: Release> Iterator
    for Bfs<'_, Graph<N, E, AN, AE, D, Tag>, S, Q, Tag>
{
    type Item = NodeId<Tag>;

    fn next(&mut self) -> Option<Self::Item> {
        let scratch = &mut self.scratch.scratch;
        let id = *scratch.frontier.get(self.read)?;
        self.read += 1;
        self.graph.for_each_neighbor(id, |other| {
            if scratch.visits.mark(other) {
                scratch.push(other);
            }
        });
        Some(id)
    }
}

impl<N, E, AN: Release, AE: Release, D: Direction, Tag, S: VisitSet<Tag>, Q: Release> FusedIterator
    for Bfs<'_, Graph<N, E, AN, AE, D, Tag>, S, Q, Tag>
{
}

impl<N, E, AN: Release, AE: Release, D: Direction, Tag, S: VisitSet<Tag>, Q: Release>
    WalkSession<Bfs<'_, Graph<N, E, AN, AE, D, Tag>, S, Q, Tag>>
{
    /// Queries this frozen session, never marks from a previous graph.
    pub fn is_visited(&self, id: NodeId<Tag>) -> Option<bool> {
        self.walk.is_visited(id)
    }

    /// Seeds an exhausted segment without clearing marks. An invalid start or a
    /// still-active segment leaves the entire session unchanged.
    pub fn try_continue(&mut self, starts: &[NodeId<Tag>]) -> Result<(), TraversalError> {
        if self.walk.read != self.walk.scratch.scratch.frontier.len() {
            return Err(TraversalError::SegmentActive);
        }
        self.walk.graph.validate_sources(starts)?;
        self.walk.scratch.scratch.frontier.clear();
        self.walk.read = 0;
        self.walk.seed(starts);
        Ok(())
    }
}

impl<'a, N, E, AN: Release, AE: Release, D: Direction, Tag, S: VisitSet<Tag>, Q: Release>
    Dfs<'a, Graph<N, E, AN, AE, D, Tag>, S, Q, Tag, D>
{
    pub(super) fn start_one(
        graph: &'a Graph<N, E, AN, AE, D, Tag>,
        start: NodeId<Tag>,
        scratch: &'a mut DfsWorkspace<S, Q, Tag, D>,
    ) -> Result<Self, TraversalError> {
        let frame = graph.dfs_frame(start).ok_or(TraversalError::InvalidStart)?;
        Self::start(
            graph,
            Sources::Single(Some(PrimedRoot { node: start, frame })),
            scratch,
        )
    }

    pub(super) fn start_many(
        graph: &'a Graph<N, E, AN, AE, D, Tag>,
        starts: &'a [NodeId<Tag>],
        scratch: &'a mut DfsWorkspace<S, Q, Tag, D>,
    ) -> Result<Self, TraversalError> {
        Self::start(graph, Sources::Many(starts.iter()), scratch)
    }

    fn start(
        graph: &'a Graph<N, E, AN, AE, D, Tag>,
        sources: Sources<'a, Tag, D::Frame<Tag>>,
        scratch: &'a mut DfsWorkspace<S, Q, Tag, D>,
    ) -> Result<Self, TraversalError> {
        scratch.scratch.prepare(graph)?;
        Ok(Self {
            graph,
            scratch,
            sources,
        })
    }

    /// Queries discovery at this point in preorder; pending roots are not pre-marked.
    pub fn is_visited(&self, id: NodeId<Tag>) -> Option<bool> {
        self.graph
            .node(id)
            .map(|_| self.scratch.scratch.visits.marked(id))
    }

    /// Keeps this precise graph borrow, all pending roots and the partially expanded frames.
    pub fn into_session(self) -> WalkSession<Self> {
        WalkSession { walk: self }
    }
}

impl<N, E, AN: Release, AE: Release, D: Direction, Tag, S: VisitSet<Tag>, Q: Release> Iterator
    for Dfs<'_, Graph<N, E, AN, AE, D, Tag>, S, Q, Tag, D>
{
    type Item = NodeId<Tag>;

    fn next(&mut self) -> Option<Self::Item> {
        let scratch = &mut self.scratch.scratch;
        loop {
            let other = if let Some(at) = scratch.frontier.last_mut() {
                if let Some(neighbor) = self.graph.dfs_step(at) {
                    neighbor
                } else {
                    let _ = scratch.frontier.pop();
                    continue;
                }
            } else {
                match &mut self.sources {
                    Sources::Single(root) => {
                        let root = root.take()?;
                        scratch.visits.mark(root.node);
                        scratch.push(root.frame);
                        return Some(root.node);
                    }
                    Sources::Many(roots) => *roots.next()?,
                }
            };
            if scratch.visits.mark(other) {
                scratch.push(
                    self.graph
                        .dfs_frame(other)
                        .expect("discovered node is live"),
                );
                return Some(other);
            }
        }
    }
}

impl<N, E, AN: Release, AE: Release, D: Direction, Tag, S: VisitSet<Tag>, Q: Release> FusedIterator
    for Dfs<'_, Graph<N, E, AN, AE, D, Tag>, S, Q, Tag, D>
{
}

impl<'a, N, E, AN: Release, AE: Release, D: Direction, Tag, S: VisitSet<Tag>, Q: Release>
    WalkSession<Dfs<'a, Graph<N, E, AN, AE, D, Tag>, S, Q, Tag, D>>
{
    /// Queries the discovered set without resuming traversal.
    pub fn is_visited(&self, id: NodeId<Tag>) -> Option<bool> {
        self.walk.is_visited(id)
    }

    /// Seeds another segment once the previous DFS has returned None. No pending
    /// root or partially expanded frame is ever silently discarded.
    pub fn try_continue(&mut self, starts: &'a [NodeId<Tag>]) -> Result<(), TraversalError> {
        if !self.walk.scratch.scratch.frontier.is_empty() || !self.walk.sources.is_empty() {
            return Err(TraversalError::SegmentActive);
        }
        self.walk.graph.validate_sources(starts)?;
        self.walk.sources = Sources::Many(starts.iter());
        Ok(())
    }
}
