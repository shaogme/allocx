use allocx::{
    core::Release,
    graph::{BfsScratch, DfsScratch, DiGraph, RemovedEdges},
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
    if graph.try_bfs_out(a, &mut bfs).map(Iterator::last) != Ok(Some(b))
        || graph.try_dfs_out(a, &mut dfs).map(Iterator::count) != Ok(2)
    {
        return false;
    }
    let mut removed = RemovedEdges::new_in(alloc);
    graph.try_extract_node_into(a, &mut removed) == Ok(1)
        && removed.as_slice() == [(edge, 7)]
        && graph.edge(edge).is_none()
        && graph.node(b) == Some(&2)
}
