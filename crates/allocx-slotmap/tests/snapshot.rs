#![cfg(feature = "serde")]
use allocx_bench::HostSystem;
use allocx_slotmap::{DefaultTag, SlotMap, SlotMapValuesSeed};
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
fn sparse_table_exports_only_live_values_and_rebuilds_fresh_keys() {
    let mut map = SlotMap::new_in(HostSystem);
    let stale = map.try_insert(1u32).expect("valid fixture");
    let second = map.try_insert(2).expect("valid fixture");
    assert_eq!(map.remove(stale), Some(1));
    let reused = map.try_insert(7).expect("valid fixture");
    assert_ne!(stale, reused);
    let gone = map.try_insert(3).expect("valid fixture");
    map.remove(gone);
    let logical: Vec<_> = map.iter().map(|(_, v)| *v).collect();
    assert_ser_tokens(
        &map.values_snapshot_v1(),
        &[
            Token::Tuple { len: 2 },
            Token::U8(1),
            Token::Seq { len: Some(2) },
            Token::U32(logical[0]),
            Token::U32(logical[1]),
            Token::SeqEnd,
            Token::TupleEnd,
        ],
    );
    let wire = to_string(&map.values_snapshot_v1()).expect("valid fixture");
    struct NewTag;
    let out = SlotMapValuesSeed::<u32, _, NewTag>::with_tag_in(HostSystem)
        .with_max_values(2)
        .deserialize(&mut Deserializer::from_str(&wire))
        .expect("valid fixture");
    assert_eq!(out.iter().map(|(_, v)| *v).collect::<Vec<_>>(), logical);
    assert_eq!(out.issued_slot_span(), 2);
    assert_eq!(map.get(second), Some(&2));
}

#[test]
fn malformed_stream_or_allocation_failure_drops_staged_values() {
    for wire in [
        "[0,[]]",
        "[1,[] ,1]",
        "[1,[1,2,3]]",
        "[1,[1,false]]",
        "[1,[1]",
    ] {
        let a = GrantRecorder::<_, 2>::new(HostSystem);
        assert!(
            SlotMapValuesSeed::<u32, _, DefaultTag>::with_tag_in(&a)
                .with_max_values(2)
                .deserialize(&mut Deserializer::from_str(wire))
                .is_err(),
            "{wire}"
        );
        assert_eq!((a.live(), a.mismatches()), (0, 0));
    }
    let items = (0..96).collect::<Vec<u32>>();
    let wire = to_string(&(1u8, items)).expect("valid fixture");
    let a = GrantRecorder::<_, 2>::new(HostSystem);
    let success = FaultInjectingAllocator::new(&a, None);
    drop(
        SlotMapValuesSeed::<u32, _, DefaultTag>::with_tag_in(&success)
            .deserialize(&mut Deserializer::from_str(&wire))
            .expect("valid fixture"),
    );
    for n in 1..=success.requests_seen() {
        let gate = FaultInjectingAllocator::new(&a, NonZeroUsize::new(n));
        assert!(
            SlotMapValuesSeed::<u32, _, DefaultTag>::with_tag_in(&gate)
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
    let run = |limit, wire| {
        SlotMapValuesSeed::<Payload, _, DefaultTag>::with_tag_in(&a)
            .with_max_values(limit)
            .deserialize(&mut Deserializer::from_str(wire))
    };
    let wire = "[1,[1,99]]";
    assert!(catch_unwind(AssertUnwindSafe(|| run(2, wire))).is_err());
    assert_eq!(DROPPED.swap(0, Ordering::Relaxed), 1);
    assert!(run(1, wire).is_err());
    assert_eq!(DROPPED.swap(0, Ordering::Relaxed), 1);
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}
