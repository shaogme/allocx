//! Allocator-selected directed and undirected multigraphs.
//!
//! Node and edge keys survive unrelated edits, but identify entries only within the
//! issuing graph. No global allocator is selected, including by the traversal helpers.
//!
//! The optional `serde` feature exports topology, not process-local keys. Use
//! `try_snapshot_in(scratch)` to serialize a v1 tuple containing direction, node values
//! and edges addressed by zero-based ordinals. `GraphSeed::with_allocators` takes separate
//! endpoints for nodes, edges and temporary ordinal storage. Parallel edges and self-loops
//! survive; adjacency order and keys embedded in payloads are not restored.
//!
//! ```
//! # use allocx_bench::HostSystem;
//! use allocx_graph::{BfsScratch, DiGraph, RemovedEdges};
//!
//! let mut graph = DiGraph::with_allocators(HostSystem, HostSystem);
//! let a = graph.try_add_node("A").expect("node storage");
//! let b = graph.try_add_node("B").expect("node storage");
//! let first = graph.try_link(a, b, 1).expect("edge storage");
//! let second = graph.try_link(a, b, 2).expect("edge storage");
//! assert_eq!(graph.unlink(first), Some(1));
//!
//! let mut workspace = BfsScratch::with_allocators(HostSystem, HostSystem);
//! assert_eq!(graph.try_bfs(a, &mut workspace).expect("scratch storage").last(), Some(b));
//!
//! let mut removed = RemovedEdges::new_in(HostSystem);
//! assert_eq!(graph.try_extract_node_into(a, &mut removed).expect("output storage"), "A");
//! assert_eq!(removed.as_slice(), &[(second, 2)]);
//! assert!(graph.edge(second).is_none());
//! ```
#![no_std]
#![forbid(unsafe_code)]

mod graph;
mod graph_views;
mod interface;
#[cfg(feature = "serde")]
mod snapshot;
mod traversal;
#[cfg(feature = "serde")]
pub use snapshot::{GraphSeed, GraphSnapshot, SnapshotRef, SnapshotScratch};

pub use allocx_core::{
    ExactOnly, PushError, ReserveError,
    typed::{GrantPolicy, Growth, ReservePolicy},
};
pub use allocx_slotmap::DefaultTag;

pub use graph::{
    DiGraph, Directed, Direction, Edges, Graph, RemovedEdgeRecords, RemovedEdges, StorageStats,
    UnGraph, Undirected,
};
pub use graph_views::{EdgeMut, EdgeRef, RemovedEdge};
pub use interface::{
    EdgeId, ExtractNodeError, LinkError, LinkErrorKind, NodeId, TakeNodeError, TraversalError,
};
pub use traversal::{
    Bfs, BfsScratch, BfsWorkspace, Dfs, DfsScratch, DfsWorkspace, ScratchStats, SparseBfsScratch,
    SparseDfsScratch, SparseVisits, VisitSet, WalkSession,
};
