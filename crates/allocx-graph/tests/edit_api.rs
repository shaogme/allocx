use core::{cell::Cell, error::Error};
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx_bench::HostSystem;
use allocx_core::{AllocError, ReserveError};
use allocx_graph::{
    DiGraph, Directed, EdgeRef, ExtractNodeError, Graph, LinkErrorKind, RemovedEdge,
    RemovedEdgeRecords, ReservePolicy, TakeNodeError, TraversalError, UnGraph,
};
use allocx_testkit::{GrantFault, GrantRecorder};

struct Brand;

#[derive(Debug, PartialEq, Eq)]
struct Label(u8);

struct NoDebug;

#[derive(Debug)]
struct Bomb<'a>(&'a Cell<usize>, &'a Cell<bool>);

impl Drop for Bomb<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
        assert!(!self.1.replace(false), "injected destructor failure");
    }
}

#[test]
fn errors_borrow_rejected_weights_without_debug_and_preserve_cause() {
    let edges = GrantRecorder::<_, 1>::new(HostSystem);
    let mut graph = DiGraph::with_allocators(HostSystem, &edges);
    let a = graph.try_add_node(()).expect("fixture node");
    let stale = graph.try_add_node(()).expect("fixture node");
    graph.remove_node(stale).expect("live node");
    let error = graph.try_link(stale, a, NoDebug).expect_err("edge refused");
    assert!(matches!(error.as_value(), NoDebug));
    assert!(error.source().is_none());
    assert!(error.to_string().contains("source"));
    assert!(format!("{error:?}").contains("InvalidSource"));
    assert!(matches!(error.into_value(), NoDebug));
    edges.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
    let error = graph.try_link(a, a, NoDebug).expect_err("edge refused");
    let reason: ReserveError = AllocError::quota_exceeded().into();
    assert_eq!(error.kind(), LinkErrorKind::Reserve(reason));
    for e in [
        &error as &dyn Error,
        &error.kind(),
        &ExtractNodeError::Reserve(reason),
        &TraversalError::Visited(reason),
        &TraversalError::Frontier(reason),
    ] {
        assert_eq!(
            e.source()
                .expect("reserve failure")
                .downcast_ref::<ReserveError>(),
            Some(&reason)
        );
        assert!(e.to_string().contains(&reason.to_string()));
    }
    assert!(TakeNodeError::HasEdges.source().is_none());
    assert_ne!(
        TakeNodeError::HasEdges.to_string(),
        TakeNodeError::InvalidNode.to_string()
    );
}

#[test]
fn edge_cursor_clones_and_weight_views_need_no_clone_on_weights_or_tag() {
    let mut graph =
        Graph::<_, _, _, _, Directed, Brand>::with_tag_and_allocators(HostSystem, HostSystem);
    let a = graph.try_add_node(1).expect("fixture node");
    let b = graph.try_add_node(2).expect("fixture node");
    let one = graph.try_link(a, a, Label(10)).expect("fixture edge");
    let two = graph.try_link(a, b, Label(20)).expect("fixture edge");
    let three = graph.try_link(b, a, Label(30)).expect("fixture edge");

    let mut view = graph.incident_edges(a).expect("live endpoint");
    let edge = view.next().expect("remaining item");
    let mut fork = view.clone();
    let copied: EdgeRef<'_, Label, Brand> = edge;
    assert_eq!(edge, copied);
    assert!(format!("{view:?}").contains("Edges"));
    assert_ne!(edge, fork.next().expect("remaining item"));
    assert_eq!(fork.next().expect("remaining item").id(), three);
    assert_eq!(fork.next(), None);
    assert_eq!(view.map(|e| e.id()).collect::<Vec<_>>(), [one, three]);

    {
        let mut nodes = graph.nodes_mut();
        assert_eq!(nodes.len(), 2);
        let (_, value) = nodes.next_back().expect("remaining item");
        *value += 2;
        assert_eq!(nodes.len(), 1);
        *nodes.next().expect("remaining item").1 += 2;
        assert!(nodes.next_back().is_none());
    }
    assert_eq!((graph.node(a), graph.node(b)), (Some(&3), Some(&4)));

    {
        let mut edges = graph.edges_mut();
        let first = edges.next().expect("remaining item");
        let last = edges.next_back().expect("remaining item");
        let middle = edges.next().expect("remaining item");
        assert_eq!(edges.len(), 0);
        for item in [first, last, middle] {
            let id = item.id();
            let endpoints = item.endpoints();
            assert_eq!(
                endpoints,
                if id == one {
                    [a, a]
                } else if id == two {
                    [a, b]
                } else {
                    [b, a]
                }
            );
            item.into_weight().0 += 1;
        }
        assert!(edges.next().is_none());
    }
    assert_eq!(graph.edge(three), Some(&Label(31)));
}

#[test]
fn empty_target_fast_paths_validate_both_keys_and_only_skip_absent_roles() {
    let mut directed = DiGraph::with_allocators(HostSystem, HostSystem);
    let a = directed.try_add_node(()).expect("fixture node");
    let b = directed.try_add_node(()).expect("fixture node");
    let empty = directed.try_add_node(()).expect("fixture node");
    let stale = directed.try_add_node(()).expect("fixture node");
    let ab = directed.try_link(a, b, ()).expect("fixture edge");
    let aa = directed.try_link(a, a, ()).expect("fixture edge");
    directed.remove_node(stale).expect("live node");
    assert!(directed.edges_between(stale, empty).is_none());
    assert!(directed.edges_between(a, stale).is_none());
    assert_eq!(
        directed
            .edges_between(a, empty)
            .expect("both nodes live")
            .next(),
        None
    );
    assert_eq!(
        directed
            .edges_between(b, a)
            .expect("both nodes live")
            .next(),
        None
    );
    assert_eq!(
        directed
            .edges_between(a, b)
            .expect("both nodes live")
            .next()
            .expect("remaining item")
            .id(),
        ab
    );
    assert_eq!(
        directed
            .edges_between(a, a)
            .expect("both nodes live")
            .next()
            .expect("remaining item")
            .id(),
        aa
    );

    let mut undirected = UnGraph::with_allocators(HostSystem, HostSystem);
    let a = undirected.try_add_node(()).expect("fixture node");
    let b = undirected.try_add_node(()).expect("fixture node");
    let edge = undirected.try_link(b, a, ()).expect("fixture edge");
    assert_eq!(
        undirected
            .edges_between(a, b)
            .expect("both nodes live")
            .next()
            .expect("remaining item")
            .id(),
        edge
    );
    assert_eq!(
        undirected
            .edges_between(b, a)
            .expect("both nodes live")
            .next()
            .expect("remaining item")
            .id(),
        edge
    );
    assert_eq!(
        undirected
            .neighbors(a)
            .expect("live node")
            .collect::<Vec<_>>(),
        [b]
    );
}

#[test]
fn record_extraction_prepares_once_and_preserves_original_endpoints() {
    let output = GrantRecorder::<_, 1>::new(HostSystem);
    let mut graph = UnGraph::with_allocators(HostSystem, HostSystem);
    let a = graph.try_add_node('a').expect("fixture node");
    let b = graph.try_add_node('b').expect("fixture node");
    let ab = graph
        .try_link(a, b, String::from("ab"))
        .expect("fixture edge");
    let ba = graph
        .try_link(b, a, String::from("ba"))
        .expect("fixture edge");
    let aa = graph
        .try_link(a, a, String::from("aa"))
        .expect("fixture edge");
    let bb = graph
        .try_link(b, b, String::from("bb"))
        .expect("fixture edge");
    let mut records = RemovedEdgeRecords::new_in(&output);
    records
        .try_reserve_with(1, ReservePolicy::exact())
        .expect("one output slot");
    assert!(
        records
            .try_push_reserved(RemovedEdge {
                id: bb,
                endpoints: [b, b],
                weight: String::from("prefix")
            })
            .is_ok()
    );

    let output_before = (records.allocation_request(), records.granted_bytes());
    let graph_before = (graph.edge_storage(), graph.node_storage());
    output.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
    assert!(matches!(
        graph.try_extract_node_records_into_with_policy(a, &mut records, ReservePolicy::exact()),
        Err(ExtractNodeError::Reserve(_))
    ));
    assert_eq!(
        (records.allocation_request(), records.granted_bytes()),
        output_before
    );
    assert_eq!((graph.edge_storage(), graph.node_storage()), graph_before);
    assert_eq!(records.len(), 1);
    assert_eq!(graph.undirected_degree(a), Some(4));
    assert_eq!(
        graph.try_extract_node_records_into_with_policy(a, &mut records, ReservePolicy::exact()),
        Ok('a')
    );
    assert_eq!(records.len(), 4);
    assert_eq!(records[0].weight, "prefix");
    for (id, expected) in [
        (ab, ([a, b], "ab")),
        (ba, ([b, a], "ba")),
        (aa, ([a, a], "aa")),
    ] {
        let entry = records[1..]
            .iter()
            .find(|record| record.id == id)
            .expect("exported edge");
        assert_eq!((entry.endpoints, entry.weight.as_str()), expected);
        assert!(graph.edge(id).is_none());
    }
    assert_eq!(graph.undirected_degree(b), Some(2));
    drop(records);
    assert_eq!((output.live(), output.mismatches()), (0, 0));
}

#[test]
fn unlink_commits_before_panicking_drop_and_clear_preserves_history() {
    let nodes = GrantRecorder::<_, 1>::new(HostSystem);
    let edges = GrantRecorder::<_, 1>::new(HostSystem);
    let drops = Cell::new(0);
    let armed = Cell::new(false);
    let edge = || Bomb(&drops, &armed);
    let mut graph = DiGraph::with_allocators(&nodes, &edges);
    let a = graph.try_add_node(1).expect("fixture node");
    let b = graph.try_add_node(2).expect("fixture node");
    let ids = [
        graph.try_link(a, a, edge()).expect("fixture edge"),
        graph.try_link(a, b, edge()).expect("fixture edge"),
        graph.try_link(b, a, edge()).expect("fixture edge"),
        graph.try_link(b, b, edge()).expect("fixture edge"),
    ];
    let grants = (
        graph.node_storage().granted_bytes,
        graph.edge_storage().granted_bytes,
    );
    let requests = (nodes.generation(), edges.generation());

    armed.set(true);
    assert!(catch_unwind(AssertUnwindSafe(|| graph.remove_node(a))).is_err());
    assert_eq!(graph.node(a), Some(&1));
    assert_eq!((graph.edge_count(), drops.get()), (3, 1));
    let remaining: Vec<_> = graph.edges().map(|e| (e.id(), e.endpoints())).collect();
    for (id, [src, dst]) in remaining {
        assert!(
            graph
                .out_edges(src)
                .expect("live endpoint")
                .any(|e| e.id() == id)
        );
        assert!(
            graph
                .in_edges(dst)
                .expect("live endpoint")
                .any(|e| e.id() == id)
        );
    }
    assert_eq!(graph.remove_node(a), Some(1));
    assert_eq!(graph.remove_node(a), None);
    assert_eq!((graph.edge_count(), drops.get()), (1, 3));
    let loop_id = ids[3];
    armed.set(true);
    assert!(catch_unwind(AssertUnwindSafe(|| graph.clear_edges())).is_err());
    assert!(graph.edge(loop_id).is_none());
    assert_eq!(graph.in_edges(b).expect("live endpoint").count(), 0);
    assert_eq!(graph.out_edges(b).expect("live endpoint").count(), 0);
    assert_eq!(graph.node(b), Some(&2));
    let newer = graph.try_link(b, b, edge()).expect("fixture edge");
    assert!(!ids.contains(&newer));
    graph.clear();
    graph.clear();
    assert_eq!(
        [graph.node_count(), graph.edge_count(), drops.get()],
        [0, 0, 5]
    );
    assert_eq!(
        (
            graph.node_storage().granted_bytes,
            graph.edge_storage().granted_bytes
        ),
        grants
    );
    assert_eq!((nodes.generation(), edges.generation()), requests);
    let recycled = graph.try_add_node(3).expect("fixture node");
    assert_ne!(recycled, a);
    assert_ne!(recycled, b);
    assert_ne!(
        graph
            .try_link(recycled, recycled, edge())
            .expect("fixture edge"),
        newer
    );
    drop(graph);
    assert_eq!([nodes.live(), edges.live(), drops.get()], [0, 0, 6]);
}

#[test]
fn panicking_node_drop_during_clear_leaves_only_isolated_nodes() {
    let drops = Cell::new(0);
    let armed = Cell::new(true);
    let mut graph = DiGraph::with_allocators(HostSystem, HostSystem);
    let a = graph.try_add_node(Bomb(&drops, &armed)).expect("live node");
    let b = graph.try_add_node(Bomb(&drops, &armed)).expect("live node");
    let edge = graph.try_link(a, b, ()).expect("fixture edge");
    assert!(catch_unwind(AssertUnwindSafe(|| graph.clear())).is_err());
    assert!(graph.edge(edge).is_none());
    assert_eq!(
        [graph.node_count(), graph.edge_count(), drops.get()],
        [1, 0, 1]
    );
    let remaining = graph.nodes().next().expect("remaining item").0;
    assert_eq!(
        graph
            .incident_edges(remaining)
            .expect("live endpoint")
            .count(),
        0
    );
    graph.clear();
    assert_eq!((graph.node_count(), drops.get()), (0, 2));
}
