use core::mem::forget;
use std::collections::HashSet;

use allocx_bench::HostSystem;
use allocx_core::AllocError;
use allocx_graph::{BfsScratch, DfsScratch, DiGraph, TraversalError, UnGraph};
use allocx_testkit::{GrantFault, GrantRecorder};

fn abandon<T>(value: T) {
    forget(value);
}

#[test]
fn bfs_visits_layers_and_dfs_descends_before_visiting_pending_siblings() {
    let mut graph = DiGraph::with_allocators(HostSystem, HostSystem);
    let [a, b, c, d, e, outside] = [0, 1, 2, 3, 4, 5].map(|i| graph.try_add_node(i).expect("node"));
    // Order matters to this check. The model below derives the order from
    // actual outgoing edges rather than specifying any public insertion order.
    for (u, v) in [
        (a, c),
        (a, b),
        (b, b),
        (b, d),
        (c, e),
        (d, c),
        (e, a),
        (e, a),
        (outside, a),
    ] {
        let _ = graph.try_link(u, v, ()).expect("edge");
    }
    let first = graph
        .out_edges(a)
        .expect("live")
        .next()
        .expect("outgoing")
        .other(a);
    assert_eq!(first, Some(b));
    let mut bfs = BfsScratch::with_allocators(HostSystem, HostSystem);
    let mut dfs = DfsScratch::with_allocators(HostSystem, HostSystem);
    assert_eq!(
        graph
            .try_bfs_out(a, &mut bfs)
            .expect("working space")
            .collect::<Vec<_>>(),
        [a, b, c, d, e]
    );
    assert_eq!(
        graph
            .try_dfs_out(a, &mut dfs)
            .expect("working space")
            .collect::<Vec<_>>(),
        [a, b, d, c, e]
    );
    assert_eq!(
        graph
            .try_bfs_out(outside, &mut bfs)
            .expect("working space")
            .count(),
        6
    );
}

#[test]
fn frozen_undirected_walkers_handle_vacancies_reuse_and_early_exit() {
    let visited = GrantRecorder::<_, 1>::new(HostSystem);
    let queue = GrantRecorder::<_, 1>::new(HostSystem);
    let mut graph = UnGraph::with_allocators(HostSystem, HostSystem);
    let keys: Vec<_> = (0..73)
        .map(|n| graph.try_add_node(n).expect("node"))
        .collect();
    for &dead in &keys[2..72] {
        assert!(graph.take_isolated_node(dead).is_ok());
    }
    let [a, b, far] = [keys[0], keys[1], keys[72]];
    let _ = graph.try_link(far, a, ()).expect("undirected edge");
    let _ = graph.try_link(a, b, ()).expect("edge");
    let _ = graph.try_link(b, b, ()).expect("loop");
    let mut bfs = BfsScratch::with_allocators(&visited, &queue);
    let mut dfs = DfsScratch::with_allocators(HostSystem, HostSystem);
    let first = graph
        .try_bfs(far, &mut bfs)
        .expect("working space")
        .collect::<Vec<_>>();
    assert_eq!(first, [far, a, b]);
    let stats = bfs.storage();
    assert!(stats.visited_requested_bytes >= 10);
    assert_eq!(visited.generation(), 1);
    assert_eq!(queue.generation(), 1);
    let already = graph.try_bfs(a, &mut bfs).expect("uses old capacity");
    abandon(already); // Keeping no output cannot keep a reference or an owned edge.
    assert_eq!(
        graph
            .try_bfs(b, &mut bfs)
            .expect("can reuse scratch")
            .count(),
        3
    );
    assert_eq!(bfs.storage(), stats);
    assert_eq!((visited.generation(), queue.generation()), (1, 1));

    let mut reversed = graph.try_dfs(b, &mut dfs).expect("space");
    assert_eq!(reversed.next(), Some(b));
    assert_eq!(reversed.next(), Some(a));
    assert_eq!(reversed.next(), Some(far));
    assert_eq!(reversed.next(), None);
    assert_eq!(reversed.next(), None);

    let recycled = graph.try_add_node(74).expect("reused historical slot");
    // The worst-case capacity follows all live nodes, even for this isolated start.
    assert!(matches!(
        graph.try_bfs(keys[71], &mut bfs),
        Err(TraversalError::InvalidStart)
    ));
    assert_eq!(
        graph
            .try_bfs(recycled, &mut bfs)
            .expect("isolated start")
            .collect::<Vec<_>>(),
        [recycled]
    );

    let mut other = UnGraph::<_, (), _, _>::with_allocators(HostSystem, HostSystem);
    let one = other.try_add_node(1).expect("node");
    assert_eq!(
        other
            .try_bfs(one, &mut bfs)
            .expect("reuse in another graph")
            .count(),
        1
    );
    assert_eq!(
        other
            .try_dfs(one, &mut dfs)
            .expect("reuse in another graph")
            .count(),
        1
    );
    assert_eq!((visited.generation(), queue.generation()), (1, 2));
}

#[test]
fn failed_second_scratch_issuance_changes_no_graph_state_and_allows_retry() {
    let visited = GrantRecorder::<_, 1>::new(HostSystem);
    let queue = GrantRecorder::<_, 1>::new(HostSystem);
    let mut graph = DiGraph::with_allocators(HostSystem, HostSystem);
    let a = graph.try_add_node(1).expect("node");
    let b = graph.try_add_node(2).expect("node");
    let dead = graph.try_add_node(3).expect("node");
    assert_eq!(graph.take_isolated_node(dead), Ok(3));
    let e = graph.try_link(a, b, 7).expect("edge");
    let before = (graph.node_storage(), graph.edge_storage());
    let mut bfs = BfsScratch::with_allocators(&visited, &queue);

    visited.inject(GrantFault::Refuse(AllocError::exhausted()));
    assert!(matches!(
        graph.try_bfs_out(dead, &mut bfs),
        Err(TraversalError::InvalidStart)
    ));
    assert_eq!(visited.generation(), 0);
    assert!(
        matches!(graph.try_bfs_out(a, &mut bfs), Err(TraversalError::Visited(err)) if err == AllocError::exhausted().into())
    );
    assert_eq!(queue.generation(), 0);

    queue.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
    assert!(
        matches!(graph.try_bfs_out(a, &mut bfs), Err(TraversalError::Frontier(err)) if err == AllocError::quota_exceeded().into())
    );
    assert_eq!((visited.generation(), queue.generation()), (1, 0));
    assert!(bfs.storage().visited_granted_bytes > 0);
    assert_eq!(bfs.storage().frontier_granted_bytes, 0);
    assert_eq!(before, (graph.node_storage(), graph.edge_storage()));
    assert_eq!(graph.endpoints(e), Some([a, b]));
    let walked: HashSet<_> = graph
        .try_bfs_out(a, &mut bfs)
        .expect("scratch retry")
        .collect();
    assert_eq!(walked, [a, b].into());
    assert_eq!((visited.generation(), queue.generation()), (1, 1));
    drop(bfs);
    assert_eq!(
        [
            (visited.live(), visited.mismatches()),
            (queue.live(), queue.mismatches())
        ],
        [(0, 0); 2]
    );
}

#[test]
fn eager_undirected_bfs_matches_public_neighbor_order_with_both_roles_and_parallel_loops() {
    let mut graph = UnGraph::with_allocators(HostSystem, HostSystem);
    let [a, b, c, d, isolated] =
        [0, 1, 2, 3, 4].map(|n| graph.try_add_node(n).expect("valid traversal fixture"));
    for (src, dst) in [
        (c, a),
        (a, b),
        (a, a),
        (b, a),
        (a, d),
        (a, a),
        (c, b),
        (b, c),
    ] {
        graph
            .try_link(src, dst, ())
            .expect("valid traversal fixture");
    }
    for start in [a, b, c, d, isolated] {
        let mut order = vec![start];
        let mut seen = HashSet::from([start]);
        let mut i = 0;
        while i < order.len() {
            let node = order[i];
            for neighbor in graph.neighbors(node).expect("live") {
                if seen.insert(neighbor) {
                    order.push(neighbor);
                }
            }
            i += 1;
        }
        let mut scratch = BfsScratch::with_allocators(HostSystem, HostSystem);
        assert_eq!(
            graph
                .try_bfs(start, &mut scratch)
                .expect("valid traversal fixture")
                .collect::<Vec<_>>(),
            order
        );
    }
}
