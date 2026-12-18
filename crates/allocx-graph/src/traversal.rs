use core::iter::FusedIterator;

use allocx_bitvec::BitVec;
use allocx_core::{Release, typed::ReservePolicy};
use allocx_slotmap::DefaultTag;
use allocx_vec::Vec;

use super::{
    graph::{Cursor, Direction, Graph},
    interface::{NodeId, TraversalError},
};

struct Scratch<T, V: Release, Q: Release> {
    visited: BitVec<V>,
    frontier: Vec<T, Q>,
}

/// Caller-owned visited bitmap and queue for breadth-first traversal.
pub struct BfsScratch<V: Release, Q: Release, Tag = DefaultTag> {
    scratch: Scratch<NodeId<Tag>, V, Q>,
}

/// Caller-owned visited bitmap and stack of resumable depth-first frames.
pub struct DfsScratch<V: Release, Q: Release, Tag = DefaultTag> {
    scratch: Scratch<Cursor<Tag>, V, Q>,
}

/// Exact requests and authorized bytes of an algorithm's two private buffers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScratchStats {
    /// Request bytes used for the visited bitmap.
    pub visited_requested_bytes: usize,
    /// Authorized bytes used for the visited bitmap.
    pub visited_granted_bytes: usize,
    /// Request bytes used for the queue or stack.
    pub frontier_requested_bytes: usize,
    /// Authorized bytes used for the queue or stack.
    pub frontier_granted_bytes: usize,
}

/// A breadth-first traversal borrowing both the graph and its working storage.
pub struct Bfs<'a, G, V: Release, Q: Release, Tag = DefaultTag> {
    graph: &'a G,
    scratch: &'a mut BfsScratch<V, Q, Tag>,
    read: usize,
}

/// A stack-based preorder depth-first traversal borrowing immutable topology.
pub struct Dfs<'a, G, V: Release, Q: Release, Tag = DefaultTag> {
    graph: &'a G,
    scratch: &'a mut DfsScratch<V, Q, Tag>,
    start: Option<NodeId<Tag>>,
}

impl<V: Release, Q: Release> BfsScratch<V, Q> {
    /// Creates empty working storage without issuing any block.
    pub fn with_allocators(visited: V, queue: Q) -> Self {
        Self::with_tag_and_allocators(visited, queue)
    }
}

impl<V: Release, Q: Release, Tag> BfsScratch<V, Q, Tag> {
    /// Creates empty working storage for a statically tagged graph.
    pub fn with_tag_and_allocators(visited: V, queue: Q) -> Self {
        Self {
            scratch: Scratch::new(visited, queue),
        }
    }

    /// Observes the two current scratch grants separately.
    pub fn storage(&self) -> ScratchStats {
        self.scratch.storage()
    }
}

impl<V: Release, Q: Release> DfsScratch<V, Q> {
    /// Creates empty working storage without issuing any block.
    pub fn with_allocators(visited: V, stack: Q) -> Self {
        Self::with_tag_and_allocators(visited, stack)
    }
}

impl<V: Release, Q: Release, Tag> DfsScratch<V, Q, Tag> {
    /// Creates empty working storage for a statically tagged graph.
    pub fn with_tag_and_allocators(visited: V, stack: Q) -> Self {
        Self {
            scratch: Scratch::new(visited, stack),
        }
    }

    /// Observes the two current scratch grants separately.
    pub fn storage(&self) -> ScratchStats {
        self.scratch.storage()
    }
}

impl<'a, N, E, AN, AE, D, V, Q, Tag> Bfs<'a, Graph<N, E, AN, AE, D, Tag>, V, Q, Tag>
where
    AN: Release,
    AE: Release,
    D: Direction,
    V: Release,
    Q: Release,
{
    pub(super) fn start(
        graph: &'a Graph<N, E, AN, AE, D, Tag>,
        start: NodeId<Tag>,
        scratch: &'a mut BfsScratch<V, Q, Tag>,
    ) -> Result<Self, TraversalError> {
        if graph.node(start).is_none() {
            return Err(TraversalError::InvalidStart);
        }
        scratch
            .scratch
            .prepare(graph.slot_span(), graph.node_count())?;
        scratch.scratch.discover(start);
        scratch.scratch.push(start);
        Ok(Self {
            graph,
            scratch,
            read: 0,
        })
    }
}

impl<N, E, AN, AE, D, V, Q, Tag> Iterator for Bfs<'_, Graph<N, E, AN, AE, D, Tag>, V, Q, Tag>
where
    AN: Release,
    AE: Release,
    D: Direction,
    V: Release,
    Q: Release,
{
    type Item = NodeId<Tag>;

    fn next(&mut self) -> Option<Self::Item> {
        let scratch = &mut self.scratch.scratch;
        let node = *scratch.frontier.get(self.read)?;
        self.read += 1;
        let mut cursor = self
            .graph
            .neighbor_cursor(node)
            .expect("discovered node is live");
        while let Some(other) = self.graph.next_neighbor(&mut cursor) {
            if scratch.discover(other) {
                scratch.push(other);
            }
        }
        Some(node)
    }
}

impl<N, E, AN, AE, D, V, Q, Tag> FusedIterator for Bfs<'_, Graph<N, E, AN, AE, D, Tag>, V, Q, Tag>
where
    AN: Release,
    AE: Release,
    D: Direction,
    V: Release,
    Q: Release,
{
}

impl<'a, N, E, AN, AE, D, V, Q, Tag> Dfs<'a, Graph<N, E, AN, AE, D, Tag>, V, Q, Tag>
where
    AN: Release,
    AE: Release,
    D: Direction,
    V: Release,
    Q: Release,
{
    pub(super) fn start(
        graph: &'a Graph<N, E, AN, AE, D, Tag>,
        start: NodeId<Tag>,
        scratch: &'a mut DfsScratch<V, Q, Tag>,
    ) -> Result<Self, TraversalError> {
        let cursor = graph
            .neighbor_cursor(start)
            .ok_or(TraversalError::InvalidStart)?;
        scratch
            .scratch
            .prepare(graph.slot_span(), graph.node_count())?;
        scratch.scratch.discover(start);
        scratch.scratch.push(cursor);
        Ok(Self {
            graph,
            scratch,
            start: Some(start),
        })
    }
}

impl<N, E, AN, AE, D, V, Q, Tag> Iterator for Dfs<'_, Graph<N, E, AN, AE, D, Tag>, V, Q, Tag>
where
    AN: Release,
    AE: Release,
    D: Direction,
    V: Release,
    Q: Release,
{
    type Item = NodeId<Tag>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(start) = self.start.take() {
            return Some(start);
        }
        let scratch = &mut self.scratch.scratch;
        loop {
            let at = scratch.frontier.last_mut()?;
            if let Some(other) = self.graph.next_neighbor(at) {
                if scratch.discover(other) {
                    let next = self
                        .graph
                        .neighbor_cursor(other)
                        .expect("edge endpoint is live");
                    scratch.push(next);
                    return Some(other);
                }
            } else {
                let _ = scratch.frontier.pop();
            }
        }
    }
}

impl<N, E, AN, AE, D, V, Q, Tag> FusedIterator for Dfs<'_, Graph<N, E, AN, AE, D, Tag>, V, Q, Tag>
where
    AN: Release,
    AE: Release,
    D: Direction,
    V: Release,
    Q: Release,
{
}

impl<T, V: Release, Q: Release> Scratch<T, V, Q> {
    fn new(visited: V, frontier: Q) -> Self {
        Self {
            visited: BitVec::new_in(visited),
            frontier: Vec::new_in(frontier),
        }
    }

    fn prepare(&mut self, span: usize, live: usize) -> Result<(), TraversalError> {
        // Previous visits are not a caller-owned result. If the second issuance fails,
        // the first buffer may have changed its grant, but the graph has not changed.
        self.visited
            .try_resize_bits(span, false, ReservePolicy::KNOWN)
            .map_err(TraversalError::Visited)?;
        let additional = live.saturating_sub(self.frontier.len());
        self.frontier
            .try_reserve_with(additional, ReservePolicy::KNOWN)
            .map_err(TraversalError::Frontier)?;
        self.visited.fill(false);
        self.frontier.clear();
        Ok(())
    }

    fn discover<Tag>(&mut self, node: NodeId<Tag>) -> bool {
        !self
            .visited
            .replace_bit(node.key().slot_index(), true)
            .expect("issued position covered")
    }

    fn push(&mut self, entry: T) {
        assert!(
            self.frontier.try_push_reserved(entry).is_ok(),
            "one entry per live node"
        );
    }

    fn storage(&self) -> ScratchStats {
        ScratchStats {
            visited_requested_bytes: self.visited.requested_bytes(),
            visited_granted_bytes: self.visited.granted_bytes(),
            frontier_requested_bytes: self.frontier.requested_bytes(),
            frontier_granted_bytes: self.frontier.granted_bytes(),
        }
    }
}
