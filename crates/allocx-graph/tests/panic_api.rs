#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_graph::{Directed, Direction, Graph, Undirected};
use allocx_testkit::FaultInjectingAllocator;
use core::{cell::Cell, num::NonZeroUsize};
use std::panic::{AssertUnwindSafe, catch_unwind};

struct Weight<'a>(&'a Cell<u32>);

impl Drop for Weight<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

fn roles<D: Direction>() {
    let edges = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let drops = Cell::new(0);
    let mut g = Graph::<_, _, _, _, D>::with_allocators(HostSystem, &edges);
    let a = g.add_node_or_panic(1);
    let stale = g.add_node_or_panic(2);
    assert_eq!(g.take_isolated_node(stale), Ok(2));
    for ([src, dst], attempts) in [([stale, a], 0), ([a, stale], 0), ([a, a], 1)] {
        assert!(
            catch_unwind(AssertUnwindSafe(|| g.link_or_panic(
                src,
                dst,
                Weight(&drops)
            )))
            .is_err()
        );
        assert_eq!(edges.requests_seen(), attempts);
        assert_eq!(g.edge_count(), 0);
        assert_eq!(g.incident_edges(a).expect("live").count(), 0);
    }
    assert_eq!(drops.get(), 3);
    let e = g.link_or_panic(a, a, Weight(&drops));
    assert_eq!(g.endpoints(e), Some([a, a]));
    let weight = g.unlink(e).expect("published once");
    assert!(g.unlink(e).is_none());
    drop(weight);
    assert_eq!(drops.get(), 4);
}

#[test]
fn invalid_endpoints_and_quota_refusal_drop_only_unpublished_weights() {
    roles::<Directed>();
    roles::<Undirected>();
}
