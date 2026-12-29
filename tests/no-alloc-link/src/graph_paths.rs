use allocx::{
    core::Release,
    graph::{BfsScratch, DfsScratch, DiGraph, RemovedEdgeRecords, RemovedEdges, ReservePolicy},
};

pub fn exercise<A: Release>(alloc: &A) -> bool {
    let mut graph = DiGraph::with_allocators(alloc, alloc);
    let Ok(a) = graph.try_add_node(1) else {
        return false;
    };
    let Ok(b) = graph.try_add_node(2) else {
        return false;
    };
    let Ok(edge) = graph.try_link(a, b, 7) else {
        return false;
    };
    let mut bfs = BfsScratch::with_allocators(alloc, alloc);
    let mut dfs = DfsScratch::with_allocators(alloc, alloc);
    if graph.try_bfs(a, &mut bfs).map(Iterator::last) != Ok(Some(b))
        || graph.try_dfs(a, &mut dfs).map(Iterator::count) != Ok(2)
    {
        return false;
    }
    let mut removed = RemovedEdges::new_in(alloc);
    if graph.try_extract_node_into(a, &mut removed) != Ok(1)
        || removed.as_slice() != [(edge, 7)]
        || graph.edge(edge).is_some()
        || graph.node(b) != Some(&2)
    {
        return false;
    }
    let Ok(loop_id) = graph.try_link(b, b, 5) else {
        return false;
    };
    for item in graph.edges_mut() {
        *item.into_weight() += 1;
    }
    let mut records = RemovedEdgeRecords::new_in(alloc);
    if graph.try_extract_node_records_into_with_policy(b, &mut records, ReservePolicy::exact())
        != Ok(2)
    {
        return false;
    }
    graph.clear();
    records
        .as_slice()
        .first()
        .is_some_and(|r| r.id == loop_id && r.endpoints == [b, b] && r.weight == 6)
}
