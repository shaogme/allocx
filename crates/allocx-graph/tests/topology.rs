use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

use allocx_bench::HostSystem;
use allocx_core::Release;
use allocx_graph::{
    DiGraph, Directed, Direction, EdgeId, Edges, Graph, NodeId, RemovedEdges, TakeNodeError,
    UnGraph, Undirected,
};

type Live<D> = Graph<u64, u64, HostSystem, HostSystem, D>;

struct Ledger {
    nodes: HashMap<NodeId, u64>,
    edges: HashMap<EdgeId, ([NodeId; 2], u64)>,
}

struct Random(u64);

impl Random {
    fn step(&mut self) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (self.0 >> 32) as usize
    }
}

impl Ledger {
    fn new() -> Self {
        Self {
            nodes: HashMap::new(),
            edges: HashMap::new(),
        }
    }

    fn check<D: Direction>(&self, graph: &Live<D>) {
        assert_eq!(graph.node_count(), self.nodes.len());
        assert_eq!(graph.edge_count(), self.edges.len());
        assert_eq!(
            graph
                .nodes()
                .map(|(id, &weight)| (id, weight))
                .collect::<HashMap<_, _>>(),
            self.nodes
        );
        assert_eq!(
            graph
                .edges()
                .map(|e| (e.id(), (e.endpoints(), *e.weight())))
                .collect::<HashMap<_, _>>(),
            self.edges
        );
        for &id in self.nodes.keys() {
            let expected: HashSet<_> = self
                .edges
                .iter()
                .filter(|(_, (nodes, _))| nodes.contains(&id))
                .map(|(&key, _)| key)
                .collect();
            let actual: Vec<_> = graph
                .incident_edges(id)
                .expect("live")
                .map(|e| e.id())
                .collect();
            assert_eq!(actual.len(), expected.len());
            assert_eq!(actual.into_iter().collect::<HashSet<_>>(), expected);
        }
    }

    fn take_node<D: Direction>(&mut self, graph: &mut Live<D>, node: NodeId) {
        let mut removed = RemovedEdges::new_in(HostSystem);
        let expected = self.nodes.remove(&node).expect("live ledger node");
        assert_eq!(
            graph.try_extract_node_into(node, &mut removed),
            Ok(expected)
        );
        let expected: HashMap<_, _> = self
            .edges
            .iter()
            .filter(|(_, (nodes, _))| nodes.contains(&node))
            .map(|(&edge, &(_, value))| (edge, value))
            .collect();
        assert_eq!(removed.len(), expected.len());
        assert_eq!(removed.iter().copied().collect::<HashMap<_, _>>(), expected);
        for (edge, _) in removed {
            assert!(graph.edge(edge).is_none());
            self.edges.remove(&edge);
        }
        assert!(graph.node(node).is_none());
    }
}

fn capture<E, A: Release>(edges: Edges<'_, E, A>) -> HashSet<EdgeId> {
    edges.map(|edge| edge.id()).collect()
}

#[test]
fn self_loops_and_parallel_edges_keep_both_roles_and_independent_weights() {
    let mut graph = DiGraph::with_allocators(HostSystem, HostSystem);
    let a = graph.try_add_node('a').expect("node");
    let b = graph.try_add_node('b').expect("node");
    let loops: Vec<_> = (0..3)
        .map(|w| graph.try_link(a, a, w).expect("loop"))
        .collect();
    let ab = graph.try_link(a, b, 3).expect("edge");
    let ab2 = graph.try_link(a, b, 4).expect("parallel edge");
    let ba = graph.try_link(b, a, 5).expect("opposite direction");
    assert_eq!(graph.take_isolated_node(a), Err(TakeNodeError::HasEdges));
    assert_eq!(graph.outgoing_count(a), Some(5));
    assert_eq!(graph.incoming_count(a), Some(4));
    assert_eq!(capture(graph.incident_edges(a).expect("live")).len(), 6);
    assert_eq!(
        graph
            .edges_between(a, b)
            .expect("live")
            .map(|edge| edge.id())
            .collect::<HashSet<_>>(),
        [ab, ab2].into()
    );
    assert_eq!(
        graph
            .edges_between(b, a)
            .expect("live")
            .map(|edge| edge.id())
            .collect::<Vec<_>>(),
        [ba]
    );

    // A loop's previous and next physical edge can be shared between roles.
    // Removing the middle one has to update both roles of both neighboring loops.
    assert_eq!(graph.unlink(loops[1]), Some(1));
    assert_eq!(graph.unlink(loops[1]), None);
    assert_eq!(
        capture(graph.in_edges(a).expect("live")),
        [ba, loops[0], loops[2]].into()
    );
    assert_eq!(
        capture(graph.out_edges(a).expect("live")),
        [ab, ab2, loops[0], loops[2]].into()
    );
    assert_eq!(graph.unlink(ab), Some(3));
    let recycled = graph.try_link(a, a, 22).expect("reuses slot");
    assert_ne!(recycled, ab);
    assert_eq!(graph.endpoints(recycled), Some([a, a]));
    *graph.edge_weight_mut(ab2).expect("live") = 11;
    *graph.node_weight_mut(b).expect("live") = 'B';
    assert_eq!(graph.edge(ab2), Some(&11));
    assert_eq!(graph.node(b), Some(&'B'));
    assert_eq!(graph.endpoints(ab), None);

    let mut removed = RemovedEdges::new_in(HostSystem);
    removed.try_push((ab, 3)).expect("prefix");
    assert_eq!(graph.try_extract_node_into(a, &mut removed), Ok('a'));
    assert_eq!(removed[0], (ab, 3));
    assert_eq!(removed.len(), 6);
    assert_eq!(
        removed[1..]
            .iter()
            .map(|pair| pair.0)
            .collect::<HashSet<_>>(),
        [ab2, ba, loops[0], loops[2], recycled].into()
    );
    assert!(graph.incident_edges(a).is_none());
    assert_eq!(
        graph.incident_edges(b).expect("isolated live node").count(),
        0
    );
    assert_eq!(graph.take_isolated_node(b), Ok('B'));
    assert_eq!(graph.take_isolated_node(b), Err(TakeNodeError::InvalidNode));
}

#[test]
fn undirected_views_deduplicate_only_the_loop_and_degree_counts_both_incidences() {
    let mut graph = UnGraph::with_allocators(HostSystem, HostSystem);
    let a = graph.try_add_node(()).expect("node");
    let b = graph.try_add_node(()).expect("node");
    let r = graph.try_link(a, a, ()).expect("loop");
    let x = graph.try_link(a, b, ()).expect("edge");
    let y = graph.try_link(b, a, ()).expect("parallel");
    assert_eq!(graph.undirected_degree(a), Some(4));
    assert_eq!(graph.undirected_degree(b), Some(2));
    assert_eq!(
        capture(graph.incident_edges(a).expect("live")),
        [r, x, y].into()
    );
    let neighbors: Vec<_> = graph.neighbors(a).expect("live").collect();
    assert_eq!(neighbors.iter().filter(|&&node| node == a).count(), 1);
    assert_eq!(neighbors.iter().filter(|&&node| node == b).count(), 2);
    assert_eq!(
        graph
            .edges_between(b, a)
            .expect("live")
            .map(|edge| edge.id())
            .collect::<HashSet<_>>(),
        [x, y].into()
    );
    assert_eq!(graph.unlink(r), Some(()));
    assert_eq!(graph.undirected_degree(a), Some(2));
}

#[test]
fn tags_distinguish_roles_not_graph_instances() {
    fn key_traits<K: Copy + Send + Sync + Eq>() {}
    key_traits::<NodeId<Rc<()>>>();
    key_traits::<EdgeId<Rc<()>>>();
    let mut left = DiGraph::<_, (), _, _, Rc<()>>::with_tag_and_allocators(HostSystem, HostSystem);
    let mut right = DiGraph::<_, (), _, _, Rc<()>>::with_tag_and_allocators(HostSystem, HostSystem);
    let a = left.try_add_node(1).expect("live");
    let b = right.try_add_node(2).expect("live");
    assert_eq!(a, b);
    assert_eq!(left.node(b), Some(&1));
    assert_eq!(right.node(a), Some(&2));
}

fn replay<D: Direction>() {
    let mut graph = Live::<D>::with_allocators(HostSystem, HostSystem);
    let mut model = Ledger::new();
    let mut node_order = Vec::new();
    let mut edge_order = Vec::new();
    let mut random = Random(0x414C_4C4F_4358);
    let count = if cfg!(miri) { 80 } else { 1_500 };
    for step in 0..count {
        match random.step() % 7 {
            _ if node_order.is_empty() => {
                let node = graph.try_add_node(step).expect("node");
                node_order.push(node);
                assert_eq!(model.nodes.insert(node, step), None);
            }
            0 if node_order.len() < 12 => {
                let node = graph.try_add_node(step).expect("node");
                node_order.push(node);
                assert_eq!(model.nodes.insert(node, step), None);
            }
            1 if node_order.len() > 1 => {
                let index = random.step() % node_order.len();
                model.take_node(&mut graph, node_order.swap_remove(index));
                edge_order.retain(|key| model.edges.contains_key(key));
            }
            2 if !edge_order.is_empty() => {
                let index = random.step() % edge_order.len();
                let edge = edge_order.swap_remove(index);
                assert_eq!(
                    graph.unlink(edge),
                    model.edges.remove(&edge).map(|(_, value)| value)
                );
                assert_eq!(graph.unlink(edge), None);
            }
            3 if !edge_order.is_empty() => {
                let key = edge_order[random.step() % edge_order.len()];
                *graph.edge_weight_mut(key).expect("live edge") = step;
                model.edges.get_mut(&key).expect("live edge").1 = step;
            }
            _ => {
                let a = node_order[random.step() % node_order.len()];
                let b = node_order[random.step() % node_order.len()];
                let edge = graph.try_link(a, b, step).expect("model edge");
                assert_eq!(model.edges.insert(edge, ([a, b], step)), None);
                edge_order.push(edge);
            }
        }
        model.check(&graph);
    }
}

#[test]
fn directed_and_undirected_match_independent_owned_edge_ledgers() {
    replay::<Directed>();
    replay::<Undirected>();
}

#[test]
fn all_short_removal_orders_preserve_the_surviving_endpoint_chains() {
    // Includes loop, reversed direction, and repeated edge, all sharing some
    // but not necessarily both roles. Exhaust all orders on native and Miri.
    for first in 0..4 {
        for second in (0..4).filter(|&i| i != first) {
            for third in (0..4).filter(|&i| i != first && i != second) {
                let last = 6 - first - second - third;
                let mut graph = DiGraph::with_allocators(HostSystem, HostSystem);
                let a = graph.try_add_node(0).expect("node");
                let b = graph.try_add_node(1).expect("node");
                let keys = [(a, a), (a, b), (b, a), (a, b)]
                    .map(|(u, v)| graph.try_link(u, v, (u, v)).expect("edge"));
                let mut model: HashMap<_, _> =
                    graph.edges().map(|e| (e.id(), *e.weight())).collect();
                for index in [first, second, third, last] {
                    let key = keys[index];
                    assert_eq!(graph.unlink(key), model.remove(&key));
                    for node in [a, b] {
                        let outgoing = model
                            .iter()
                            .filter_map(|(&key, &(u, _))| (u == node).then_some(key));
                        let incoming = model
                            .iter()
                            .filter_map(|(&key, &(_, v))| (v == node).then_some(key));
                        assert_eq!(
                            capture(graph.out_edges(node).expect("live")),
                            outgoing.collect()
                        );
                        assert_eq!(
                            capture(graph.in_edges(node).expect("live")),
                            incoming.collect()
                        );
                    }
                }
            }
        }
    }
}
