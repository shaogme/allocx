#![cfg(feature = "serde")]
use allocx_bench::HostSystem;
use allocx_rangemap::{RangeMapDeserializeSeed, RangeSetDeserializeSeed};
use allocx_testkit::{FaultInjectingAllocator, GrantRecorder};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::DeserializeSeed};
use serde_json::{Deserializer as Json, to_string};
use serde_test::{Token, assert_ser_tokens};
use std::num::NonZeroUsize;

#[derive(Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Endpoint(i16);

impl<'de> Deserialize<'de> for Endpoint {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        i16::deserialize(d).map(Self)
    }
}

impl Serialize for Endpoint {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

#[test]
fn canonical_segments_without_clone_keep_gaps_and_touching_distinct_values() {
    let a = GrantRecorder::<_, 8>::new(HostSystem);
    let raw = "[[-2,-1,7],[-1,0,8],[4,9,8]]";
    let m = RangeMapDeserializeSeed::<Endpoint, Endpoint, _>::new(&a)
        .with_item_limit(3)
        .deserialize(&mut Json::from_str(raw))
        .expect("valid fixture");
    assert_eq!(m.segment_count(), 3);
    assert_eq!(m.value_at(&Endpoint(0)), None);
    assert_eq!(m.value_at(&Endpoint(-1)), Some(&Endpoint(8)));
    assert_eq!(to_string(&m).expect("valid fixture"), raw);
    let s = RangeSetDeserializeSeed::<Endpoint, _>::new(&a)
        .deserialize(&mut Json::from_str("[[-7,0],[1,4]]"))
        .expect("valid fixture");
    assert_ser_tokens(
        &s,
        &[
            Token::Seq { len: Some(2) },
            Token::Tuple { len: 2 },
            Token::I16(-7),
            Token::I16(0),
            Token::TupleEnd,
            Token::Tuple { len: 2 },
            Token::I16(1),
            Token::I16(4),
            Token::TupleEnd,
            Token::SeqEnd,
        ],
    );
    let small = RangeMapDeserializeSeed::<i16, i16, _>::new(HostSystem)
        .deserialize(&mut Json::from_str("[[0,1,7]]"))
        .expect("valid fixture");
    assert_ser_tokens(
        &small,
        &[
            Token::Seq { len: Some(1) },
            Token::Tuple { len: 3 },
            Token::I16(0),
            Token::I16(1),
            Token::I16(7),
            Token::TupleEnd,
            Token::SeqEnd,
        ],
    );
}

#[test]
fn malformed_data_is_rejected_instead_of_normalized() {
    let a = GrantRecorder::<_, 16>::new(HostSystem);
    for raw in [
        "[[0,0,1]]",
        "[[1,0,1]]",
        "[[0,4,1],[2,5,2]]",
        "[[2,3,1],[0,1,2]]",
        "[[0,1,4],[1,5,4]]",
        "[[0,2,1],[5,6]]",
    ] {
        assert!(
            RangeMapDeserializeSeed::<i16, i16, _>::new(&a)
                .deserialize(&mut Json::from_str(raw))
                .is_err(),
            "{raw}"
        );
        assert_eq!((a.live(), a.mismatches()), (0, 0));
    }
    assert!(
        RangeSetDeserializeSeed::<u8, _>::new(&a)
            .deserialize(&mut Json::from_str("[[0,4],[4,7]]"))
            .is_err()
    );
    assert!(
        RangeSetDeserializeSeed::<u8, _>::new(&a)
            .with_item_limit(1)
            .deserialize(&mut Json::from_str("[[0,1],[2,3]]"))
            .is_err()
    );
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}

#[test]
fn allocation_failure_destroys_assembled_nodes() {
    let a = GrantRecorder::<_, 128>::new(HostSystem);
    let ranges = (0..100u16).map(|i| (i * 2, i * 2 + 1)).collect::<Vec<_>>();
    let raw = to_string(&ranges).expect("valid fixture");
    let count = {
        let bad = FaultInjectingAllocator::new(&a, None);
        let s = RangeSetDeserializeSeed::<u16, _>::new(&bad)
            .deserialize(&mut Json::from_str(&raw))
            .expect("valid fixture");
        assert_eq!(s.segment_count(), 100);
        bad.requests_seen()
    };
    assert!(count >= 2);
    for n in [1, count.div_ceil(2), count] {
        let bad = FaultInjectingAllocator::new(&a, NonZeroUsize::new(n));
        assert!(
            RangeSetDeserializeSeed::<u16, _>::new(&bad)
                .deserialize(&mut Json::from_str(&raw))
                .is_err()
        );
        assert_eq!((a.live(), a.mismatches()), (0, 0));
    }
}
