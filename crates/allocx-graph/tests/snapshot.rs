#![cfg(feature = "serde")]
use allocx_bench::HostSystem;
use allocx_graph::{DefaultTag, Directed, Graph, GraphSeed, NodeId, Undirected};
use allocx_testkit::{FaultInjectingAllocator, GrantRecorder};
use core::{array::from_fn, mem::size_of, num::NonZeroUsize};
use serde::{Deserialize, Deserializer as WireReader, de::DeserializeSeed};
use serde_json::{Deserializer, json, to_string, to_writer};
use serde_test::{Token, assert_ser_tokens};
use std::{
    io::{self, Write},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::atomic::{AtomicUsize, Ordering},
};

#[test]
fn sparse_undirected_multigraph_preserves_isolated_nodes_loops_and_parallel_endpoint_roles() {
    let mut g = Graph::<u8, u8, _, _, Undirected>::with_allocators(HostSystem, HostSystem);
    let mut ids = Vec::new();
    for n in 0..=150 {
        ids.push(g.try_add_node(n).expect("valid fixture"));
    }
    for &id in &ids[2..150] {
        g.take_isolated_node(id).expect("valid fixture");
    }
    let a = ids[0];
    let b = ids[150];
    g.try_link(b, a, 34).expect("valid fixture");
    g.try_link(b, a, 35).expect("valid fixture");
    g.try_link(b, b, 40).expect("valid fixture");
    g.try_link(b, b, 40).expect("valid fixture");
    let scratch = GrantRecorder::<_, 1>::new(HostSystem);
    let snap = g.try_snapshot_in(&scratch).expect("valid fixture");
    assert_eq!(scratch.generation(), 1);
    assert_eq!(
        scratch
            .last_goal()
            .expect("scratch request")
            .request()
            .layout()
            .size(),
        3 * size_of::<NodeId>()
    );
    let wire = to_string(&snap).expect("valid fixture");
    assert_eq!(
        wire,
        "[1,false,[0,1,150],[[2,0,34],[2,0,35],[2,2,40],[2,2,40]]]"
    );
    struct Tag;
    let out = GraphSeed::<u8, u8, _, _, _, Undirected, Tag>::with_allocators(
        HostSystem, HostSystem, HostSystem,
    )
    .with_limits(3, 4)
    .deserialize(&mut Deserializer::from_str(&wire))
    .expect("valid fixture");
    assert_eq!(out.edge_count(), 4);
    assert_eq!(out.node_count(), 3);
    let last = out
        .nodes()
        .find(|(_, v)| **v == 150)
        .expect("valid fixture")
        .0;
    assert_eq!(out.incident_edges(last).expect("valid fixture").count(), 4);
    assert_eq!(
        to_string(&out.try_snapshot_in(HostSystem).expect("valid fixture")).expect("valid fixture"),
        wire
    );
    drop(snap);
    assert_eq!((scratch.live(), scratch.mismatches()), (0, 0));
}

#[test]
fn empty_directed_tokens_and_bad_input_are_unambiguous() {
    let empty = Graph::<u8, u8, _, _>::with_allocators(HostSystem, HostSystem);
    assert_ser_tokens(
        &empty.try_snapshot_in(HostSystem).expect("valid fixture"),
        &[
            Token::Tuple { len: 4 },
            Token::U8(1),
            Token::Bool(true),
            Token::Seq { len: Some(0) },
            Token::SeqEnd,
            Token::Seq { len: Some(0) },
            Token::SeqEnd,
            Token::TupleEnd,
        ],
    );
    for wire in [
        "[2,true,[],[]]",
        "[1,false,[],[]]",
        "[1,true,[8],[[0,1,4]]]",
        "[1,true,[],[[0,0,3]]]",
        "[1,true,[3],[[18446744073709551615,0,2]]]",
        "[1,true,[8,9,10],[]]",
        "[1,true,[8,9],[[0,1,4],[1,0,2]]]",
        "[1,true,[8,9],[",
        "[1,true,[8,9],[[0,0,false]]]",
        "[1,true,[],[],0]",
    ] {
        let domains = [(); 3].map(|_| GrantRecorder::<_, 2>::new(HostSystem));
        let [a, b, c] = &domains;
        assert!(
            GraphSeed::<u8, u8, _, _, _, Directed, DefaultTag>::with_allocators(a, b, c)
                .with_limits(2, 1)
                .deserialize(&mut Deserializer::from_str(wire))
                .is_err(),
            "{wire}"
        );
        assert!(domains.iter().all(|a| (a.live(), a.mismatches()) == (0, 0)));
    }
}

#[test]
fn each_allocation_in_each_domain_cleans_all_three_domains() {
    let nodes = (0..48u32).collect::<Vec<_>>();
    let edges = (0..48u32).map(|n| [n, (n + 1) % 48, n]).collect::<Vec<_>>();
    let wire = to_string(&json!([1, true, nodes, edges])).expect("valid fixture");
    let recorders = [(); 3].map(|_| GrantRecorder::<_, 2>::new(HostSystem));
    let run = |which, n| {
        let [a, b, c] = from_fn(|i| {
            FaultInjectingAllocator::new(
                &recorders[i],
                if i == which {
                    NonZeroUsize::new(n)
                } else {
                    None
                },
            )
        });
        let outcome =
            GraphSeed::<u32, u32, _, _, _, Directed, DefaultTag>::with_allocators(&a, &b, &c)
                .deserialize(&mut Deserializer::from_str(&wire));
        let ok = outcome.is_ok();
        drop(outcome);
        assert!(
            recorders
                .iter()
                .all(|a| (a.live(), a.mismatches()) == (0, 0))
        );
        (
            ok,
            [a.requests_seen(), b.requests_seen(), c.requests_seen()],
        )
    };
    let (ok, counts) = run(usize::MAX, 0);
    assert!(ok);
    for (i, count) in counts.into_iter().enumerate() {
        assert!(count > 1);
        for n in 1..=count {
            assert!(!run(i, n).0);
        }
    }
}

struct WriteLimit(usize);

impl Write for WriteLimit {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = buf.len().min(self.0);
        if n == 0 {
            return Err(io::Error::other("output limit"));
        }
        self.0 -= n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn exporter_reports_scratch_or_sink_failure_without_changing_graph() {
    let mut graph = Graph::<u8, u8, _, _>::with_allocators(HostSystem, HostSystem);
    let n = graph.try_add_node(2).expect("valid fixture");
    graph.try_link(n, n, 9).expect("valid fixture");
    let fail = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    assert!(graph.try_snapshot_in(&fail).is_err());
    let scratch = GrantRecorder::<_, 1>::new(HostSystem);
    let snap = graph.try_snapshot_in(&scratch).expect("valid fixture");
    assert!(to_writer(WriteLimit(9), &snap).is_err());
    let mut recovered = snap.into_scratch();
    let retry = graph
        .try_snapshot_with(&mut recovered)
        .expect("reuse after writer error");
    assert_eq!(
        to_string(&retry).expect("snapshot"),
        "[1,true,[2],[[0,0,9]]]"
    );
    assert_eq!(scratch.generation(), 1);
    drop(recovered);
    assert_eq!((scratch.live(), scratch.mismatches()), (0, 0));
    assert_eq!(graph.node(n), Some(&2));
    assert_eq!(graph.edge_count(), 1);
}

static DROPPED: AtomicUsize = AtomicUsize::new(0);

struct Payload;

impl Payload {
    fn from_byte(value: u8) -> Self {
        assert_ne!(value, 99, "callback unwinds");
        Self
    }
}

impl<'de> Deserialize<'de> for Payload {
    fn deserialize<D: WireReader<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Self::from_byte(u8::deserialize(d)?))
    }
}

impl Drop for Payload {
    fn drop(&mut self) {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn payload_unwind_drops_the_prefix_and_invalid_structure_never_calls_the_payload() {
    let domains = [(); 3].map(|_| GrantRecorder::<_, 2>::new(HostSystem));
    let [a, b, c] = &domains;
    let run = |wire| {
        GraphSeed::<Payload, Payload, _, _, _, Directed, DefaultTag>::with_allocators(a, b, c)
            .with_limits(2, 2)
            .deserialize(&mut Deserializer::from_str(wire))
    };
    assert!(
        catch_unwind(AssertUnwindSafe(|| run(
            "[1,true,[1,2],[[0,1,4],[1,0,99]]]"
        )))
        .is_err()
    );
    assert_eq!(DROPPED.swap(0, Ordering::Relaxed), 3);
    assert!(run("[1,true,[1,2],[[0,1,4],[2,0,99]]]").is_err());
    assert_eq!(DROPPED.swap(0, Ordering::Relaxed), 3);
    assert!(domains.iter().all(|a| (a.live(), a.mismatches()) == (0, 0)));
}
