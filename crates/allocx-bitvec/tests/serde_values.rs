#![cfg(feature = "serde")]
use allocx_bench::HostSystem;
use allocx_bitvec::{BitVec, BitVecDeserializeSeed};
use allocx_testkit::{FaultInjectingAllocator, GrantRecorder};
use core::num::NonZeroUsize;
use serde::de::DeserializeSeed;
use serde_json::{Deserializer as Json, to_string};
use serde_test::{Token, assert_ser_tokens};

#[test]
fn fixed_lsb0_wire_at_word_and_octet_edges() {
    let a = GrantRecorder::<_, 8>::new(HostSystem);
    let x = BitVec::try_from_lsb0_bytes_in(&[5], 3, &a).expect("bits");
    assert_ser_tokens(
        &x,
        &[
            Token::Tuple { len: 3 },
            Token::U8(1),
            Token::U64(3),
            Token::Seq { len: Some(1) },
            Token::U8(5),
            Token::SeqEnd,
            Token::TupleEnd,
        ],
    );
    assert_eq!(to_string(&x).expect("valid fixture"), "[1,3,[5]]");
    drop(x);
    for n in [0usize, 1, 7, 8, 9, 31, 32, 33, 63, 64, 65, 127, 128, 129] {
        let mut v = BitVec::new_in(&a);
        for i in 0..n {
            v.try_push(i % 3 == 0).expect("valid fixture")
        }
        let text = to_string(&v).expect("valid fixture");
        let bytes = (0..n.div_ceil(8))
            .map(|byte| {
                (0..8).fold(0u8, |b, i| {
                    b | (u8::from(byte * 8 + i < n && (byte * 8 + i).is_multiple_of(3)) << i)
                })
            })
            .collect::<Vec<_>>();
        assert_eq!(
            text,
            format!("[1,{n},{}]", to_string(&bytes).expect("reference octets"))
        );
        let decoded = BitVecDeserializeSeed::new(&a)
            .with_bit_limit(n)
            .deserialize(&mut Json::from_str(&text))
            .expect("valid fixture");
        assert!(decoded.iter().eq(v.iter()))
    }
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}

#[test]
fn rejects_wrong_headers_short_long_padding_and_length_attacks() {
    let a = GrantRecorder::<_, 4>::new(HostSystem);
    for bad in [
        "[]",
        "[2,0,[]]",
        "[1,-1,[]]",
        "[1,9,[1]]",
        "[1,1,[2]]",
        "[1,0,[0]]",
        "[1,3,[5,0]]",
        "[1,3,[5],0]",
        "[1,18446744073709551615,[]]",
    ] {
        assert!(
            BitVecDeserializeSeed::new(&a)
                .deserialize(&mut Json::from_str(bad))
                .is_err(),
            "{bad}"
        );
        assert_eq!((a.live(), a.mismatches()), (0, 0));
    }
    let gen0 = a.generation();
    assert!(
        BitVecDeserializeSeed::new(&a)
            .with_bit_limit(8)
            .deserialize(&mut Json::from_str("[1,9,[1,0]]"))
            .is_err()
    );
    assert_eq!(a.generation(), gen0);
    let many = vec![42u8; 128];
    let text = format!("[1,1024,{}]", to_string(&many).expect("reference octets"));
    for fail in [1, 2, 3] {
        let bad = FaultInjectingAllocator::new(&a, NonZeroUsize::new(fail));
        assert!(
            BitVecDeserializeSeed::new(bad)
                .deserialize(&mut Json::from_str(&text))
                .is_err()
        );
        assert_eq!((a.live(), a.mismatches()), (0, 0));
    }
}
