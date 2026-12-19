#![cfg(feature = "serde")]
use allocx_bench::HostSystem;
use allocx_indextree::{DefaultTag, Forest, ForestSeed, Position};
use allocx_testkit::{FaultInjectingAllocator, GrantRecorder};
use core::num::NonZeroUsize;
use serde::{Deserialize, Deserializer as WireReader, de::DeserializeSeed};
use serde_json::{Deserializer, to_string};
use serde_test::{Token, assert_ser_tokens};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::atomic::{AtomicUsize, Ordering},
};

#[test]
fn forest_order_after_reuse_and_move_survives_but_physical_ids_do_not_travel() {
    let mut f = Forest::new_in(HostSystem);
    let a = f
        .try_insert_at(Position::LastRoot, 10u32)
        .expect("valid fixture");
    let gone = f
        .try_insert_at(Position::LastRoot, 99)
        .expect("valid fixture");
    f.erase_subtree(gone).expect("valid fixture");
    let b = f
        .try_insert_at(Position::LastRoot, 20)
        .expect("valid fixture");
    let child = f
        .try_insert_at(Position::LastChild(a), 30)
        .expect("valid fixture");
    f.try_insert_at(Position::LastChild(child), 40)
        .expect("valid fixture");
    f.move_subtree(child, Position::LastChild(b))
        .expect("valid fixture");
    f.move_subtree(b, Position::FirstRoot)
        .expect("valid fixture");
    let wire = to_string(&f.snapshot_v1()).expect("valid fixture");
    assert_eq!(wire, "[1,[[0,20],[1,30],[2,40],[0,10]]]");
    struct NewTag;
    let out = ForestSeed::<u32, _, NewTag>::with_tag_in(HostSystem)
        .with_limits(4, 2)
        .deserialize(&mut Deserializer::from_str(&wire))
        .expect("valid fixture");
    assert_eq!(to_string(&out.snapshot_v1()).expect("valid fixture"), wire);
    assert_eq!(
        out.roots()
            .map(|id| *out.get(id).expect("valid fixture"))
            .collect::<Vec<_>>(),
        [20, 10]
    );
    let empty = Forest::<u32, _>::new_in(HostSystem);
    assert_ser_tokens(
        &empty.snapshot_v1(),
        &[
            Token::Tuple { len: 2 },
            Token::U8(1),
            Token::Seq { len: Some(0) },
            Token::SeqEnd,
            Token::TupleEnd,
        ],
    );
}

#[test]
fn malformed_depth_shape_and_resource_limits_return_errors_without_leaks() {
    for wire in [
        "[2,[]]",
        "[1,[[1,8]]]",
        "[1,[[0,1],[2,2]]]",
        "[1,[[0,1],[1,2],[2,3]]]",
        "[1,[[0,1],[0,1],[0,1],[0,1]]]",
        "[1,[[0,1],[0,false]]]",
        "[1,[[0,2]],null]",
    ] {
        let a = GrantRecorder::<_, 2>::new(HostSystem);
        assert!(
            ForestSeed::<u32, _, DefaultTag>::with_tag_in(&a)
                .with_limits(3, 1)
                .deserialize(&mut Deserializer::from_str(wire))
                .is_err(),
            "{wire}"
        );
        assert_eq!((a.live(), a.mismatches()), (0, 0));
    }
}

#[test]
fn tall_chain_uses_no_recursive_container_decode_and_cleans_each_fault() {
    let len = if cfg!(miri) { 48 } else { 2048 };
    let values = (0..len).map(|i| (i, i)).collect::<Vec<(u32, u32)>>();
    let wire = to_string(&(1u8, values)).expect("valid fixture");
    let a = GrantRecorder::<_, 2>::new(HostSystem);
    let success = FaultInjectingAllocator::new(&a, None);
    let forest = ForestSeed::<u32, _, DefaultTag>::with_tag_in(&success)
        .deserialize(&mut Deserializer::from_str(&wire))
        .expect("valid fixture");
    assert_eq!(forest.len(), len as usize);
    assert_eq!(
        to_string(&forest.snapshot_v1()).expect("valid fixture"),
        wire
    );
    drop(forest);
    for n in 1..=success.requests_seen() {
        let gate = FaultInjectingAllocator::new(&a, NonZeroUsize::new(n));
        assert!(
            ForestSeed::<u32, _, DefaultTag>::with_tag_in(&gate)
                .deserialize(&mut Deserializer::from_str(&wire))
                .is_err()
        );
        assert_eq!((a.live(), a.mismatches()), (0, 0));
    }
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
    let a = GrantRecorder::<_, 2>::new(HostSystem);
    let run = |wire| {
        ForestSeed::<Payload, _, DefaultTag>::with_tag_in(&a)
            .with_limits(2, 3)
            .deserialize(&mut Deserializer::from_str(wire))
    };
    assert!(catch_unwind(AssertUnwindSafe(|| run("[1,[[0,1],[1,99]]]"))).is_err());
    assert_eq!(DROPPED.swap(0, Ordering::Relaxed), 1);
    assert!(run("[1,[[0,1],[2,99]]]").is_err());
    assert_eq!(DROPPED.swap(0, Ordering::Relaxed), 1);
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}
