#![cfg(feature = "serde")]
use allocx_bench::HostSystem;
use allocx_indexmap::{IndexMapDeserializeSeed, IndexSetDeserializeSeed};
use allocx_testkit::{FaultInjectingAllocator, GrantRecorder};
use core::{
    hash::{BuildHasherDefault, Hash, Hasher},
    num::NonZeroUsize,
};
use serde::{Deserialize, Deserializer, de::DeserializeSeed};
use serde_json::{Deserializer as Json, to_string};
use serde_test::{Token, assert_ser_tokens};
use std::{
    hash::DefaultHasher,
    panic::{AssertUnwindSafe, catch_unwind},
};

type Build = BuildHasherDefault<DefaultHasher>;

#[test]
fn encoding_follows_current_ranks_including_key_tuples() {
    let a = GrantRecorder::<_, 8>::new(HostSystem);
    let mut m = IndexMapDeserializeSeed::<(u8, u8), u8, _, _>::with_hasher_in(Build::default(), &a)
        .deserialize(&mut Json::from_str("[[[7,1],9],[[0,1],2],[[7,1],3]]"))
        .expect("valid fixture");
    assert_eq!(m.get_at(0), Some((&(7, 1), &3)));
    m.swap_ranks(0, 1).expect("valid fixture");
    assert_eq!(
        to_string(&m).expect("valid fixture"),
        "[[[0,1],2],[[7,1],3]]"
    );
    let mut s = IndexSetDeserializeSeed::<u8, _, _>::with_hasher_in(Build::default(), &a)
        .deserialize(&mut Json::from_str("[7,2,7,3]"))
        .expect("valid fixture");
    s.swap_remove_at(0).expect("valid fixture");
    assert_ser_tokens(
        &s,
        &[
            Token::Seq { len: Some(2) },
            Token::U8(3),
            Token::U8(2),
            Token::SeqEnd,
        ],
    );
    let m = IndexMapDeserializeSeed::<u8, u8, _, _>::with_hasher_in(Build::default(), &a)
        .deserialize(&mut Json::from_str("[[7,1]]"))
        .expect("valid fixture");
    assert_ser_tokens(
        &m,
        &[
            Token::Seq { len: Some(1) },
            Token::Tuple { len: 2 },
            Token::U8(7),
            Token::U8(1),
            Token::TupleEnd,
            Token::SeqEnd,
        ],
    );
}

#[derive(Debug)]
struct Rep(u8, u8);

impl PartialEq for Rep {
    fn eq(&self, rhs: &Self) -> bool {
        self.0 == rhs.0
    }
}

impl Eq for Rep {}

impl Hash for Rep {
    fn hash<H: Hasher>(&self, h: &mut H) {
        assert_ne!(self.0, 99, "user hash");
        self.0.hash(h)
    }
}

impl<'de> Deserialize<'de> for Rep {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let (id, serial) = <(u8, u8)>::deserialize(d)?;
        Ok(Self(id, serial))
    }
}

#[test]
fn duplicates_keep_first_key_last_value_but_spend_input_quota() {
    let a = GrantRecorder::<_, 8>::new(HostSystem);
    let raw = "[[[1,2],3],[[1,4],5]]";
    let decode = |limit| {
        IndexMapDeserializeSeed::<Rep, u8, _, _>::with_hasher_in(Build::default(), &a)
            .with_item_limit(limit)
            .deserialize(&mut Json::from_str(raw))
    };
    let m = decode(2).expect("valid fixture");
    let (rep, value) = m.get_at(0).expect("valid fixture");
    assert_eq!(m.len(), 1);
    assert_eq!((rep.1, *value), (2, 5));
    drop(m);
    assert!(decode(1).is_err());
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            IndexSetDeserializeSeed::<Rep, _, _>::with_hasher_in(Build::default(), &a)
                .deserialize(&mut Json::from_str("[[1,2],[99,0]]"))
        }))
        .is_err()
    );
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}

#[test]
fn all_streaming_growth_failures_retire_both_blocks() {
    let a = GrantRecorder::<_, 8>::new(HostSystem);
    let rows = (0..32).map(|n| (n, n * 2)).collect::<Vec<_>>();
    let text = to_string(&rows).expect("valid fixture");
    let mut fail = 1;
    loop {
        let bad = FaultInjectingAllocator::new(&a, NonZeroUsize::new(fail));
        let r = IndexMapDeserializeSeed::<u32, u32, _, _>::with_hasher_in(Build::default(), &bad)
            .deserialize(&mut Json::from_str(&text));
        let done = r.is_ok();
        if done {
            assert_eq!(bad.requests_seen() + 1, fail);
        }
        drop(r);
        assert_eq!((a.live(), a.mismatches()), (0, 0));
        if done {
            break;
        }
        fail += 1;
        assert!(fail < 64);
    }
    assert!(fail > 4);
}

#[test]
fn strict_seeds_distinguish_duplicates_excess_and_resource_refusals() {
    let a = GrantRecorder::<_, 8>::new(HostSystem);
    for raw in [
        "[[[3,0],1],[[3,1],2],[[6,0],3]]",
        "[[[3,0],1],[[6,0],3],[[3,1],2]]",
    ] {
        let decode = |limit| {
            IndexMapDeserializeSeed::<Rep, u8, _, _>::with_hasher_in(Build::default(), &a)
                .reject_duplicates()
                .with_item_limit(limit)
                .deserialize(&mut Json::from_str(raw))
        };
        assert!(
            decode(3)
                .expect_err("rejected fixture")
                .to_string()
                .contains("duplicate ordered-map key")
        );
        assert!(
            decode(1)
                .expect_err("rejected fixture")
                .to_string()
                .contains("input item limit exceeded")
        );
    }
    for raw in ["[[3,0],[3,1],[6,0]]", "[[3,0],[6,0],[3,1]]"] {
        let decode = |limit| {
            IndexSetDeserializeSeed::<Rep, _, _>::with_hasher_in(Build::default(), &a)
                .with_item_limit(limit)
                .reject_duplicates()
                .deserialize(&mut Json::from_str(raw))
        };
        assert!(
            decode(3)
                .expect_err("rejected fixture")
                .to_string()
                .contains("duplicate ordered-set key")
        );
        assert!(
            decode(1)
                .expect_err("rejected fixture")
                .to_string()
                .contains("input item limit exceeded")
        );
    }
    let zero = IndexSetDeserializeSeed::<Rep, _, _>::with_hasher_in(Build::default(), &a)
        .reject_duplicates()
        .with_item_limit(0)
        .deserialize(&mut Json::from_str("[]"))
        .expect("valid fixture");
    assert!(zero.is_empty());
    let fault = FaultInjectingAllocator::new(&a, NonZeroUsize::new(2));
    let error = IndexMapDeserializeSeed::<u8, u8, _, _>::with_hasher_in(Build::default(), &fault)
        .reject_duplicates()
        .deserialize(&mut Json::from_str("[[1,2]]"))
        .expect_err("rejected fixture");
    assert!(!error.to_string().contains("duplicate"));
    assert_eq!(fault.requests_seen(), 2);
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}
