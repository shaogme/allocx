use core::{mem::size_of, slice};
use std::collections::{HashSet, VecDeque};

use allocx_bench::HostSystem;
use allocx_core::AllocError;
use allocx_graph::{
    BfsScratch, DfsScratch, DiGraph, EdgeId, SparseBfsScratch, SparseDfsScratch, TraversalError,
    UnGraph,
};
use allocx_testkit::{GrantFault, GrantRecorder};

#[test]
fn discovered_is_not_delivered_and_only_exhausted_segments_accept_new_sources() {
    let mut g = DiGraph::with_allocators(HostSystem, HostSystem);
    let [a, b, c, d, e, stale] =
        [1, 2, 3, 4, 5, 6].map(|v| g.try_add_node(v).expect("valid traversal fixture"));
    g.try_link(a, b, ()).expect("valid traversal fixture");
    g.try_link(b, c, ()).expect("valid traversal fixture");
    g.try_link(d, e, ()).expect("valid traversal fixture");
    g.take_isolated_node(stale)
        .expect("valid traversal fixture");
    let replacement = g.try_add_node(7).expect("valid traversal fixture");
    let sources = [a, a];
    let extra = [a, d, d];
    let invalid = [a, stale];
    let mut scratch = BfsScratch::with_allocators(HostSystem, HostSystem);
    let mut walk = g
        .try_bfs_many(&sources, &mut scratch)
        .expect("valid traversal fixture");
    assert_eq!(walk.next(), Some(a));
    assert_eq!(walk.is_visited(b), Some(true));
    assert_eq!(walk.is_visited(stale), None);
    assert_eq!(walk.is_visited(replacement), Some(false));
    let mut held = walk.into_session();
    assert_eq!(
        held.try_continue(&extra),
        Err(TraversalError::SegmentActive)
    );
    let mut walk = held.resume();
    assert_eq!(walk.by_ref().collect::<Vec<_>>(), [b, c]);
    assert_eq!(walk.next(), None);
    let mut held = walk.into_session();
    assert_eq!(
        held.try_continue(&invalid),
        Err(TraversalError::InvalidStart)
    );
    assert_eq!(held.is_visited(d), Some(false));
    held.try_continue(&extra).expect("valid traversal fixture");
    let mut walk = held.resume();
    assert_eq!(walk.by_ref().collect::<Vec<_>>(), [d, e]);
    let mut held = walk.into_session();
    held.try_continue(&[]).expect("valid traversal fixture");
    assert_eq!(held.resume().next(), None);
    assert_eq!(
        g.try_bfs_many(&[d, a, a], &mut scratch)
            .expect("valid traversal fixture")
            .collect::<Vec<_>>(),
        [d, a, e, b, c]
    );
}

#[test]
fn dfs_resumes_partly_expanded_frames_and_does_not_premark_later_roots() {
    let mut g = DiGraph::with_allocators(HostSystem, HostSystem);
    let [a, b, c, d, e, obsolete] =
        [1, 2, 3, 4, 5, 6].map(|v| g.try_add_node(v).expect("valid traversal fixture"));
    g.try_link(a, c, ()).expect("valid traversal fixture");
    g.try_link(a, b, ()).expect("valid traversal fixture");
    g.try_link(b, c, ()).expect("valid traversal fixture");
    g.try_link(c, a, ()).expect("valid traversal fixture");
    g.take_isolated_node(obsolete)
        .expect("valid traversal fixture");
    let mut scratch = SparseDfsScratch::with_allocators(HostSystem, HostSystem);
    let roots = [a, c, d, d];
    let next = [c, e];
    let bad = [e, obsolete];
    let mut walk = g
        .try_dfs_many(&roots, &mut scratch)
        .expect("valid traversal fixture");
    assert_eq!(walk.next(), Some(a));
    assert_eq!(walk.is_visited(c), Some(false));
    let mut held = walk.into_session();
    assert_eq!(held.is_visited(a), Some(true));
    assert_eq!(held.try_continue(&next), Err(TraversalError::SegmentActive));
    let mut walk = held.resume();
    assert_eq!(walk.by_ref().collect::<Vec<_>>(), [b, c, d]);
    assert_eq!(walk.next(), None);
    let mut held = walk.into_session();
    assert_eq!(held.try_continue(&bad), Err(TraversalError::InvalidStart));
    assert_eq!(held.is_visited(e), Some(false));
    held.try_continue(&next).expect("valid traversal fixture");
    assert_eq!(held.resume().collect::<Vec<_>>(), [e]);
}

#[test]
fn reused_dense_marks_match_sparse_and_reference_through_word_boundaries() {
    let mut dense = BfsScratch::with_allocators(HostSystem, HostSystem);
    let mut sparse = SparseBfsScratch::with_allocators(HostSystem, HostSystem);
    let mut dense_dfs = DfsScratch::with_allocators(HostSystem, HostSystem);
    let mut sparse_dfs = SparseDfsScratch::with_allocators(HostSystem, HostSystem);
    for n in [
        usize::BITS as usize + 1,
        0,
        3,
        usize::BITS as usize - 1,
        usize::BITS as usize,
        usize::BITS as usize + 1,
        3,
    ] {
        let mut g = UnGraph::with_allocators(HostSystem, HostSystem);
        let ids: Vec<_> = (0..n)
            .map(|v| g.try_add_node(v).expect("valid traversal fixture"))
            .collect();
        for (i, &id) in ids.iter().enumerate() {
            if i % 3 != 1 {
                g.try_link(id, ids[(i + 3) % n], ())
                    .expect("valid traversal fixture");
                g.try_link(id, id, ()).expect("valid traversal fixture");
            }
        }
        let sources = ids.first().map_or(&[][..], slice::from_ref);
        let a = g
            .try_bfs_many(sources, &mut dense)
            .expect("valid traversal fixture")
            .collect::<Vec<_>>();
        let b = g
            .try_bfs_many(sources, &mut sparse)
            .expect("valid traversal fixture")
            .collect::<Vec<_>>();
        let c = g
            .try_dfs_many(sources, &mut dense_dfs)
            .expect("valid traversal fixture")
            .collect::<Vec<_>>();
        let d = g
            .try_dfs_many(sources, &mut sparse_dfs)
            .expect("valid traversal fixture")
            .collect::<Vec<_>>();
        let mut reached: HashSet<_> = sources.iter().copied().collect();
        let mut pending: VecDeque<_> = sources.iter().copied().collect();
        while let Some(node) = pending.pop_front() {
            for neighbor in g.neighbors(node).expect("valid traversal fixture") {
                if reached.insert(neighbor) {
                    pending.push_back(neighbor);
                }
            }
        }
        assert_eq!(a, b);
        assert_eq!(c, d);
        assert_eq!(c.into_iter().collect::<HashSet<_>>(), reached);
        assert_eq!(a.into_iter().collect::<HashSet<_>>(), reached);
    }
    dense.clear();
    dense.try_shrink_to_fit().expect("valid traversal fixture");
    sparse_dfs.clear();
    sparse_dfs
        .try_shrink_to_fit()
        .expect("valid traversal fixture");
    assert_eq!(dense.storage().visited_granted_bytes, 0);
    assert_eq!(sparse_dfs.storage().frontier_granted_bytes, 0);
}

#[test]
fn reservations_are_total_and_frozen_frontiers_do_not_allocate_during_continuation() {
    let visited = GrantRecorder::<_, 1>::new(HostSystem);
    let queue = GrantRecorder::<_, 1>::new(HostSystem);
    let mut s = SparseBfsScratch::with_allocators(&visited, &queue);
    queue.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
    assert!(matches!(
        s.try_reserve(100_000, 2),
        Err(TraversalError::Frontier(_))
    ));
    assert!(s.storage().visited_requested_bytes < 100);
    assert_eq!(queue.generation(), 0);
    s.try_reserve(100_000, 2).expect("valid traversal fixture");
    let mut g = DiGraph::<_, (), _, _>::with_allocators(HostSystem, HostSystem);
    let a = g.try_add_node(1).expect("valid traversal fixture");
    let b = g.try_add_node(2).expect("valid traversal fixture");
    let before = (visited.generation(), queue.generation());
    let mut first = g.try_bfs(a, &mut s).expect("valid traversal fixture");
    assert_eq!(first.by_ref().collect::<Vec<_>>(), [a]);
    let mut held = first.into_session();
    held.try_continue(&[b]).expect("valid traversal fixture");
    assert_eq!(held.resume().count(), 1);
    s.try_reserve(100_000, 2).expect("valid traversal fixture");
    assert_eq!((visited.generation(), queue.generation()), before);
    s.clear();
    s.try_shrink_to_fit().expect("valid traversal fixture");
    assert_eq!((visited.live(), queue.live()), (0, 0));
}

#[test]
fn directed_stack_only_retains_the_next_outgoing_key_per_node() {
    let mut d = DiGraph::<_, (), _, _>::with_allocators(HostSystem, HostSystem);
    let mut u = UnGraph::<_, (), _, _>::with_allocators(HostSystem, HostSystem);
    let a = d.try_add_node(1).expect("valid traversal fixture");
    let b = u.try_add_node(1).expect("valid traversal fixture");
    let mut ds = DfsScratch::with_allocators(HostSystem, HostSystem);
    let mut us = DfsScratch::with_allocators(HostSystem, HostSystem);
    assert_eq!(
        d.try_dfs(a, &mut ds)
            .expect("valid traversal fixture")
            .count(),
        1
    );
    assert_eq!(
        u.try_dfs(b, &mut us)
            .expect("valid traversal fixture")
            .count(),
        1
    );
    assert_eq!(
        ds.storage().frontier_requested_bytes,
        size_of::<Option<EdgeId>>()
    );
    assert!(ds.storage().frontier_requested_bytes < us.storage().frontier_requested_bytes);
}

#[test]
fn idle_shrink_is_fallible_per_domain_and_retained_storage_can_be_retried() {
    let visited = GrantRecorder::<_, 1>::new(HostSystem);
    let queue = GrantRecorder::<_, 1>::new(HostSystem);
    let mut s = BfsScratch::with_allocators(&visited, &queue);
    let mut g = DiGraph::<_, (), _, _>::with_allocators(HostSystem, HostSystem);
    let a = g.try_add_node(1).expect("live node");
    s.try_reserve(512, 64).expect("prepaid");
    assert_eq!(g.try_bfs(a, &mut s).expect("walk").count(), 1);
    let before = s.storage();
    queue.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
    assert!(matches!(
        s.try_shrink_to_fit(),
        Err(TraversalError::Frontier(_))
    ));
    let refused = s.storage();
    assert!(refused.visited_requested_bytes < before.visited_requested_bytes);
    assert_eq!(
        refused.frontier_granted_bytes,
        before.frontier_granted_bytes
    );
    s.try_shrink_to_fit().expect("retry exact frontier");
    assert!(s.storage().frontier_requested_bytes < before.frontier_requested_bytes);
    assert_eq!(
        g.try_bfs(a, &mut s).expect("reused after refusal").count(),
        1
    );
}

#[test]
fn single_dfs_unconsumed_root_stays_undiscovered_but_session_stays_active() {
    let visited = GrantRecorder::<_, 1>::new(HostSystem);
    let stack = GrantRecorder::<_, 1>::new(HostSystem);
    let mut scratch = DfsScratch::with_allocators(&visited, &stack);
    let mut g = UnGraph::with_allocators(HostSystem, HostSystem);
    let root = g.try_add_node(1).expect("root");
    let neighbor = g.try_add_node(2).expect("neighbor");
    let other = g.try_add_node(3).expect("other component");
    let dead = g.try_add_node(4).expect("stale");
    g.take_isolated_node(dead).expect("isolated");
    g.try_link(neighbor, root, ()).expect("incoming neighbor");
    g.try_link(root, root, ()).expect("self loop");
    let sources = [other];
    let mut pending = g.try_dfs(root, &mut scratch).expect("prepared");
    assert_eq!(pending.is_visited(root), Some(false));
    let mut held = pending.into_session();
    assert_eq!(
        held.try_continue(&sources),
        Err(TraversalError::SegmentActive)
    );
    assert_eq!(held.is_visited(root), Some(false));
    pending = held.resume();
    assert_eq!(pending.next(), Some(root));
    assert_eq!(pending.is_visited(root), Some(true));
    assert_eq!(pending.is_visited(neighbor), Some(false));
    assert_eq!(pending.next(), Some(neighbor));
    assert_eq!(pending.next(), None);
    assert_eq!(pending.next(), None);
    let mut held = pending.into_session();
    held.try_continue(&sources).expect("continuation");
    assert_eq!(held.resume().collect::<Vec<_>>(), [other]);
    let before = scratch.storage();
    assert!(matches!(
        g.try_dfs(dead, &mut scratch),
        Err(TraversalError::InvalidStart)
    ));
    assert_eq!(scratch.storage(), before);
    // Leaving a prepared but unconsumed root does not affect the next graph walk.
    let _ = g.try_dfs(root, &mut scratch).expect("prepared");
    assert_eq!(
        g.try_dfs(neighbor, &mut scratch)
            .expect("fresh")
            .collect::<Vec<_>>(),
        [neighbor, root]
    );
    assert_eq!((visited.generation(), stack.generation()), (1, 1));
}
