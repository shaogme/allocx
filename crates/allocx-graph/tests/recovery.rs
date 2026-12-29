use core::{cell::Cell, num::NonZeroUsize, ptr::from_ref};
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx_bench::HostSystem;
use allocx_core::AllocError;
use allocx_graph::{
    DiGraph, ExtractNodeError, LinkErrorKind, RemovedEdges, ReservePolicy, UnGraph,
};
use allocx_testkit::{FaultInjectingAllocator, GrantFault, GrantRecorder};

#[derive(Debug)]
#[repr(align(128))]
struct Counted<'a> {
    value: u64,
    drops: &'a Cell<usize>,
    panic_next: &'a Cell<bool>,
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
        assert!(
            !self.panic_next.replace(false),
            "injected destructor unwind"
        );
    }
}

fn panic_before_commit() {
    panic!("injected allocator unwind");
}

#[test]
fn endpoint_validation_runs_before_any_edge_issuance_and_returns_original_weight() {
    let nodes = GrantRecorder::<_, 1>::new(HostSystem);
    let edges = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let mut graph = DiGraph::with_allocators(&nodes, &edges);
    assert_eq!((nodes.generation(), edges.requests_seen()), (0, 0));
    let a = graph.try_add_node(4).expect("live");
    let dead = graph.try_add_node(9).expect("live");
    assert_eq!(graph.take_isolated_node(dead), Ok(9));
    let e = graph
        .try_link(dead, dead, 5)
        .expect_err("invalid source first");
    assert_eq!(e.kind(), LinkErrorKind::InvalidSource);
    assert_eq!(e.into_value(), 5);
    let e = graph.try_link(a, dead, 6).expect_err("invalid target");
    assert_eq!(e.kind(), LinkErrorKind::InvalidTarget);
    assert_eq!(e.into_value(), 6);
    assert_eq!((graph.edge_count(), edges.requests_seen()), (0, 0));
    let e = graph
        .try_link(a, a, 7)
        .expect_err("first actual request fails");
    assert_eq!(
        e.kind(),
        LinkErrorKind::Reserve(AllocError::exhausted().into())
    );
    assert_eq!(e.into_value(), 7);
    assert_eq!(edges.requests_seen(), 1);
    assert_eq!(graph.incident_edges(a).expect("live").count(), 0);
    let e = graph.try_link(a, a, 8).expect("retry succeeds");
    assert_eq!(graph.edge(e), Some(&8));
}

#[test]
fn distinct_endpoint_refusals_leave_the_other_table_and_prefunded_insertion_untouched() {
    let nodes = GrantRecorder::<_, 1>::new(HostSystem);
    let edges = GrantRecorder::<_, 1>::new(HostSystem);
    let mut graph = DiGraph::with_allocators(&nodes, &edges);
    graph
        .try_reserve_nodes_with(1, ReservePolicy::exact())
        .expect("node slot");
    graph
        .try_reserve_edges_with(1, ReservePolicy::exact())
        .expect("edge slot");
    let a = graph.try_add_node("a").expect("reserved node");
    let e = graph.try_link(a, a, 1).expect("reserved edge");

    let before = (graph.node_storage(), graph.edge_storage());
    let addr = from_ref(graph.edge(e).expect("live"));
    edges.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
    let failure = graph.try_link(a, a, 2).expect_err("edge quota");
    assert_eq!(
        failure.kind(),
        LinkErrorKind::Reserve(AllocError::quota_exceeded().into())
    );
    assert_eq!(failure.into_value(), 2);
    assert_eq!((graph.node_storage(), graph.edge_storage()), before);
    assert_eq!(from_ref(graph.edge(e).expect("live")), addr);
    assert_eq!(graph.incident_edges(a).expect("live").count(), 1);

    nodes.inject(GrantFault::Refuse(AllocError::exhausted()));
    assert_eq!(
        graph
            .try_add_node("b")
            .expect_err("node refusal")
            .into_value(),
        "b"
    );
    assert_eq!((graph.node_storage(), graph.edge_storage()), before);
    let b = graph.try_add_node("b").expect("node relocation");
    let f = graph.try_link(a, b, 3).expect("edge relocation");
    assert_eq!(graph.endpoints(e), Some([a, a]));
    assert_eq!(graph.endpoints(f), Some([a, b]));
    assert_ne!(from_ref(graph.edge(e).expect("live")), addr);
    assert_eq!(graph.unlink(e), Some(1));
    assert_eq!(graph.unlink(f), Some(3));
    drop(graph);
    assert_eq!(
        [
            (nodes.live(), nodes.mismatches()),
            (edges.live(), edges.mismatches())
        ],
        [(0, 0); 2]
    );
}

#[test]
fn unwind_before_edge_commit_leaves_both_heads_and_old_weight_intact() {
    let edges = GrantRecorder::<_, 1>::new(HostSystem);
    let drops = Cell::new(0);
    let panic_next = Cell::new(false);
    let mut graph = DiGraph::with_allocators(HostSystem, &edges);
    graph
        .try_reserve_edges_with(1, ReservePolicy::exact())
        .expect("one edge");
    let a = graph.try_add_node(()).expect("node");
    let b = graph.try_add_node(()).expect("node");
    let one = graph
        .try_link(
            a,
            b,
            Counted {
                value: 1,
                drops: &drops,
                panic_next: &panic_next,
            },
        )
        .expect("edge");
    let before = graph.edge_storage();
    edges.inject(GrantFault::Callback(panic_before_commit));
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _ = graph.try_link(
                a,
                b,
                Counted {
                    value: 2,
                    drops: &drops,
                    panic_next: &panic_next,
                },
            );
        }))
        .is_err()
    );
    assert_eq!(graph.edge_storage(), before);
    assert_eq!(graph.outgoing_count(a), Some(1));
    assert_eq!(graph.incoming_count(b), Some(1));
    assert_eq!(graph.edge(one).expect("old edge").value, 1);
    assert_eq!(drops.get(), 1);
    drop(graph);
    assert_eq!([drops.get(), edges.live(), edges.mismatches()], [2, 0, 0]);
}

#[test]
fn extraction_refuses_before_unlink_and_detaches_before_user_drop_can_panic() {
    let nodes = GrantRecorder::<_, 1>::new(HostSystem);
    let edges = GrantRecorder::<_, 1>::new(HostSystem);
    let output = GrantRecorder::<_, 1>::new(HostSystem);
    let drops = Cell::new(0);
    let panic_next = Cell::new(false);
    let weight = |value| Counted {
        value,
        drops: &drops,
        panic_next: &panic_next,
    };
    let mut graph = UnGraph::with_allocators(&nodes, &edges);
    let a = graph.try_add_node(weight(1)).expect("node");
    let b = graph.try_add_node(weight(2)).expect("node");
    let e1 = graph.try_link(a, a, weight(3)).expect("loop");
    let e2 = graph.try_link(b, a, weight(4)).expect("incident");
    let prefix = graph.try_link(b, b, weight(5)).expect("unrelated");
    let mut removed = RemovedEdges::new_in(&output);
    removed
        .try_reserve_with(1, ReservePolicy::exact())
        .expect("one slot");
    removed
        .try_push_reserved((prefix, weight(6)))
        .expect("prefix");
    let before = (graph.node_storage(), graph.edge_storage());
    let output_before = (removed.allocation_request(), removed.granted_bytes());
    output.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
    assert_eq!(
        graph
            .try_extract_node_into(a, &mut removed)
            .expect_err("output quota"),
        ExtractNodeError::Reserve(AllocError::quota_exceeded().into())
    );
    assert_eq!((graph.node_storage(), graph.edge_storage()), before);
    assert_eq!(
        (removed.allocation_request(), removed.granted_bytes()),
        output_before
    );
    assert_eq!((graph.edge_count(), removed.len()), (3, 1));
    assert_eq!(removed[0].1.value, 6);
    assert_eq!(drops.get(), 0);

    let a_value = graph
        .try_extract_node_into(a, &mut removed)
        .expect("output grows");
    assert_eq!(a_value.value, 1);
    assert_eq!((removed.len(), removed[0].1.value), (3, 6));
    assert_eq!(drops.get(), 0);
    assert!(graph.node(a).is_none());
    assert!(graph.edge(e1).is_none() && graph.edge(e2).is_none());
    assert_eq!(graph.undirected_degree(b), Some(2));
    panic_next.set(true);
    assert!(catch_unwind(AssertUnwindSafe(|| drop(a_value))).is_err());
    assert_eq!(graph.node_count(), 1);
    assert_eq!(graph.edge(prefix).expect("unrelated loop").value, 5);
    drop(removed);
    assert_eq!(drops.get(), 4);
    drop(graph);
    assert_eq!(drops.get(), 6);
    assert_eq!([nodes.live(), edges.live(), output.live()], [0; 3]);
    assert_eq!(
        [nodes.mismatches(), edges.mismatches(), output.mismatches()],
        [0; 3]
    );
}

#[test]
fn cyclic_graph_drop_does_not_follow_edges_or_drop_twice_on_unwind() {
    let nodes = GrantRecorder::<_, 1>::new(HostSystem);
    let edges = GrantRecorder::<_, 1>::new(HostSystem);
    let drops = Cell::new(0);
    let panic_next = Cell::new(true);
    let weight = |value| Counted {
        value,
        drops: &drops,
        panic_next: &panic_next,
    };
    let mut graph = DiGraph::with_allocators(&nodes, &edges);
    let a = graph.try_add_node(weight(1)).expect("node");
    let b = graph.try_add_node(weight(2)).expect("node");
    let _ = graph.try_link(a, b, weight(3)).expect("edge");
    let _ = graph.try_link(b, a, weight(4)).expect("edge");
    assert!(catch_unwind(AssertUnwindSafe(|| drop(graph))).is_err());
    assert!((3..=4).contains(&drops.get()));
    assert_eq!(
        [
            (nodes.live(), nodes.mismatches()),
            (edges.live(), edges.mismatches())
        ],
        [(0, 0); 2]
    );
}
