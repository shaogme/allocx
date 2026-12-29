#![cfg(feature = "serde")]

use allocx_bench::HostSystem;
use allocx_graph::{DiGraph, Directed, GraphSeed, SnapshotScratch};
use allocx_testkit::{FaultInjectingAllocator, GrantRecorder};
use core::{
    num::NonZeroUsize,
    sync::atomic::{AtomicUsize, Ordering},
};
use serde::{
    Deserialize, Deserializer as WireReader,
    de::{DeserializeSeed, Error as DeError, SeqAccess, Visitor},
    forward_to_deserialize_any,
};
use serde_json::{Error, Value, json, to_string};
use std::vec::IntoIter;

struct Loose(Value);

struct LooseSequence(IntoIter<Value>);

impl<'de> SeqAccess<'de> for LooseSequence {
    type Error = Error;

    fn next_element_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<Option<S::Value>, Error> {
        self.0
            .next()
            .map(|v| seed.deserialize(Loose(v)))
            .transpose()
    }
}

// This decoder exposes all items, but never checks whether a visitor consumed them.
// The sentinel must be rejected solely because the structural field exists.
impl<'de> WireReader<'de> for Loose {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.0 {
            Value::Array(xs) => visitor.visit_seq(LooseSequence(xs.into_iter())),
            Value::String(s) if s == "poison" => Err(Error::custom("unexpected payload decoded")),
            value => value.deserialize_any(visitor),
        }
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct
        map struct enum identifier ignored_any
    }
}

static WEIGHTS_DROPPED: AtomicUsize = AtomicUsize::new(0);

struct Weight;

impl<'de> Deserialize<'de> for Weight {
    fn deserialize<D: WireReader<'de>>(d: D) -> Result<Self, D::Error> {
        u8::deserialize(d).map(|_| Self)
    }
}

impl Drop for Weight {
    fn drop(&mut self) {
        WEIGHTS_DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

fn reject(wire: Value, message: &str, edge_issues: usize, dropped: usize) {
    let domains = [(); 3].map(|_| GrantRecorder::<_, 2>::new(HostSystem));
    let [n, e, scratch] = &domains;
    let error = GraphSeed::<Weight, Weight, _, _, _, Directed>::with_allocators(n, e, scratch)
        .deserialize(Loose(wire))
        .err()
        .expect("structure must fail even for lenient formats");
    assert!(error.to_string().contains(message), "{error}");
    assert_eq!(e.generation(), edge_issues);
    assert_eq!(WEIGHTS_DROPPED.swap(0, Ordering::Relaxed), dropped);
    assert!(domains.iter().all(|d| d.live() == 0 && d.mismatches() == 0));
}

#[test]
fn visitors_reject_visible_tail_before_decoding_it_or_publishing_a_bad_edge() {
    reject(
        json!([1, true, [1], [[0, 0, 2, "poison"]]]),
        "unexpected trailing edge field",
        0,
        2,
    );
    reject(
        json!([1, true, [1], [[0, 0, 2]], "poison"]),
        "unexpected trailing graph field",
        1,
        2,
    );
    reject(
        json!([1, true, [1], [[0, 1, "poison"]]]),
        "graph endpoint ordinal out of range",
        0,
        1,
    );
}

#[test]
fn reclaim_rebuild_and_retry_snapshot_index_without_replaying_stale_ordinals() {
    let recorder = GrantRecorder::<_, 2>::new(HostSystem);
    let failing = FaultInjectingAllocator::new(&recorder, NonZeroUsize::new(2));
    let mut first = DiGraph::<u8, u8, _, _>::with_allocators(HostSystem, HostSystem);
    let a = first.try_add_node(7).expect("node");
    first.try_link(a, a, 0).expect("edge");
    let snap = first.try_snapshot_in(&failing).expect("index");
    let mut scratch = snap.into_scratch();
    let mut second = DiGraph::<u8, u8, _, _>::with_allocators(HostSystem, HostSystem);
    let b = second.try_add_node(3).expect("node");
    {
        let view = second.try_snapshot_with(&mut scratch).expect("reuse");
        assert_eq!(to_string(&view).expect("snapshot"), "[1,true,[3],[]]");
        assert_eq!(failing.requests_seen(), 1);
    }
    let c = second.try_add_node(9).expect("node");
    second.try_link(c, b, 2).expect("edge");
    assert!(second.try_snapshot_with(&mut scratch).is_err());
    assert_eq!(recorder.live(), 1);
    assert_eq!(
        to_string(&second.try_snapshot_with(&mut scratch).expect("retry")).expect("snapshot"),
        "[1,true,[3,9],[[1,0,2]]]"
    );
    drop(scratch);
    assert_eq!((recorder.live(), recorder.mismatches()), (0, 0));
    let mut empty = SnapshotScratch::new_in(HostSystem);
    assert!(first.try_snapshot_with(&mut empty).is_ok());
}
