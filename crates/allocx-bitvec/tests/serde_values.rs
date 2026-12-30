#![cfg(feature = "serde")]
use allocx_bench::HostSystem;
use allocx_bitvec::{
    BitDecodeError, BitVec, BitVecDeserializeSeed, BitWireFault, DecodeStep, Finish, GrantPolicy,
    Growth, ReserveError, ReservePolicy,
};
use allocx_testkit::{FaultInjectingAllocator, GrantRecorder};
use core::{mem::size_of, num::NonZeroUsize};
use serde::de::DeserializeSeed;
use serde_cbor::{Deserializer as Cbor, to_vec as cbor_vec};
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
        let decoded = BitVecDeserializeSeed::bounded(&a, n)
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
        "[3,0,[]]",
        "[1,-1,[]]",
        "[1,9,[1]]",
        "[1,1,[2]]",
        "[1,0,[0]]",
        "[1,3,[5,0]]",
        "[1,3,[5],0]",
        "[1,18446744073709551615,[]]",
    ] {
        assert!(
            BitVecDeserializeSeed::unbounded(&a)
                .deserialize(&mut Json::from_str(bad))
                .is_err(),
            "{bad}"
        );
        assert_eq!((a.live(), a.mismatches()), (0, 0));
    }
    let gen0 = a.generation();
    assert!(
        BitVecDeserializeSeed::bounded(&a, 8)
            .deserialize(&mut Json::from_str("[1,9,[1,0]]"))
            .is_err()
    );
    assert_eq!(a.generation(), gen0);
    let many = vec![42u8; 128];
    let text = format!("[1,1024,{}]", to_string(&many).expect("reference octets"));
    for fail in [1, 2, 3] {
        let bad = FaultInjectingAllocator::new(&a, NonZeroUsize::new(fail));
        assert!(
            BitVecDeserializeSeed::unbounded(bad)
                .deserialize(&mut Json::from_str(&text))
                .is_err()
        );
        assert_eq!((a.live(), a.mismatches()), (0, 0));
    }
}

#[test]
fn explicit_v2_is_bytes_and_json_arrays_roundtrip_in_both_versions() {
    let a = GrantRecorder::<_, 4>::new(HostSystem);
    let x = BitVec::try_from_lsb0_bytes_in(&[0xff, 1], 9, &a).expect("bits");
    for n in [1, 3] {
        let mut buf = vec![75; n];
        assert!(x.wire_v2_into(&mut buf).is_err());
        assert_eq!(buf, vec![75; n]);
    }
    let mut scratch = [0; 2];
    let v2 = x.wire_v2_into(&mut scratch).expect("exact");
    assert_ser_tokens(
        &v2,
        &[
            Token::Tuple { len: 3 },
            Token::U8(2),
            Token::U64(9),
            Token::Bytes(&[0xff, 1]),
            Token::TupleEnd,
        ],
    );
    let v1_cbor = [0x83, 1, 9, 0x82, 0x18, 0xff, 1];
    let v2_cbor = [0x83, 2, 9, 0x42, 0xff, 1];
    assert_eq!(cbor_vec(&x).expect("seq"), v1_cbor);
    assert_eq!(cbor_vec(&v2).expect("bytes"), v2_cbor);
    for data in [&v1_cbor[..], &v2_cbor[..]] {
        let mut reader = Cbor::from_slice(data);
        let y = BitVecDeserializeSeed::bounded(&a, 9)
            .decode(&mut reader)
            .expect("CBOR");
        reader.end().expect("one item");
        assert_eq!(x, y);
        let y = BitVecDeserializeSeed::bounded(&a, 9)
            .decode(&mut Cbor::from_reader(data))
            .expect("unborrowed CBOR");
        assert_eq!(x, y);
    }
    let json = to_string(&v2).expect("json");
    assert_eq!(json, "[2,9,[255,1]]");
    let mut reader = Json::from_str(&json);
    assert_eq!(
        x,
        BitVecDeserializeSeed::bounded(&a, 9)
            .decode(&mut reader)
            .expect("json v2")
    );
    reader.end().expect("one item");
}

#[test]
fn wire_faults_and_native_format_failures_are_distinct() {
    let a = GrantRecorder::<_, 4>::new(HostSystem);
    for (text, wanted) in [
        ("[]", BitWireFault::MissingVersion),
        ("[93]", BitWireFault::UnsupportedVersion(93)),
        ("[1]", BitWireFault::MissingLength),
        (
            "[2,128]",
            BitWireFault::LimitExceeded {
                bits: 128,
                max_bits: 64,
            },
        ),
        ("[1,0]", BitWireFault::MissingPayload),
        ("[1,9,[0]]", BitWireFault::ShortPayload),
        ("[2,8,[0,0]]", BitWireFault::LongPayload),
        ("[1,8,[0],0]", BitWireFault::ExtraField),
    ] {
        assert!(
            matches!(BitVecDeserializeSeed::bounded(&a,64).decode(&mut Json::from_str(text)),Err(BitDecodeError::Wire(f)) if f==wanted),
            "{text}"
        );
        assert_eq!((a.live(), a.mismatches()), (0, 0));
    }
    for text in ["[", "[1,8,[", "[1,\"9\",[]]", "[1,8,[999]]"] {
        assert!(
            matches!(
                BitVecDeserializeSeed::unbounded(&a).decode(&mut Json::from_str(text)),
                Err(BitDecodeError::Format(_))
            ),
            "{text}"
        );
    }
    let start = a.generation();
    for v in [1, 2] {
        for r in 1..8 {
            for high in r..8 {
                let text = format!("[{v},{r},[{}]]", 1 << high);
                assert!(matches!(
                    BitVecDeserializeSeed::unbounded(&a).decode(&mut Json::from_str(&text)),
                    Err(BitDecodeError::Wire(BitWireFault::NonZeroPadding))
                ));
            }
        }
        let text = format!("[{v},4294967295,[]]");
        assert!(matches!(
            BitVecDeserializeSeed::unbounded(&a).decode(&mut Json::from_str(&text)),
            Err(BitDecodeError::Wire(BitWireFault::ShortPayload))
        ));
    }
    if usize::BITS < 64 {
        assert!(matches!(
            BitVecDeserializeSeed::unbounded(&a)
                .decode(&mut Json::from_str("[2,18446744073709551615,[]]")),
            Err(BitDecodeError::Wire(BitWireFault::LengthOverflow(u64::MAX)))
        ));
    }
    for (raw, fault) in [
        (&[0x83, 2, 9, 0x41, 255][..], BitWireFault::ShortPayload),
        (
            &[0x83, 2, 9, 0x43, 255, 1, 0][..],
            BitWireFault::LongPayload,
        ),
        (
            &[0x83, 2, 9, 0x42, 255, 2][..],
            BitWireFault::NonZeroPadding,
        ),
    ] {
        assert!(
            matches!(BitVecDeserializeSeed::unbounded(&a).decode(&mut Cbor::from_slice(raw)),Err(BitDecodeError::Wire(f)) if f==fault)
        );
    }
    assert_eq!(a.generation(), start);
    let mut reader = Json::from_str("[1,0,[]] [2,0,[]]");
    assert!(
        BitVecDeserializeSeed::unbounded(&a)
            .decode(&mut reader)
            .is_ok()
    );
    assert!(reader.end().is_err());
}

#[test]
fn policy_reaches_contiguous_and_streaming_payloads() {
    let a = GrantRecorder::<_, 4>::new(HostSystem);
    let denied = ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 0 });
    let version2 = [0x83, 2, 9, 0x42, 255, 1];
    let version1 = [0x83, 1, 9, 0x82, 0x18, 255, 1];
    for bytes in [&version2[..], &version1[..]] {
        let r = BitVecDeserializeSeed::bounded(&a, 9)
            .with_policy(denied)
            .decode(&mut Cbor::from_slice(bytes));
        assert!(matches!(
            r,
            Err(BitDecodeError::Storage {
                step: DecodeStep::Payload,
                error: ReserveError::GrantCeilingTooSmall { max_bytes: 0, .. }
            })
        ));
    }
    assert_eq!(a.generation(), 0);
}

#[test]
fn growth_and_finish_rejections_release_every_record() {
    let a = GrantRecorder::<_, 4>::new(HostSystem);
    let n = 5 * usize::BITS as usize;
    let payload = to_string(&vec![255u8; n / 8]).expect("fixture");
    for version in [1, 2] {
        let text = format!("[{version},{n},{payload}]");
        for (fail, step) in [
            (1, DecodeStep::Payload),
            (2, DecodeStep::Payload),
            (3, DecodeStep::Finish),
        ] {
            let fault = FaultInjectingAllocator::new(&a, NonZeroUsize::new(fail));
            let r = BitVecDeserializeSeed::bounded(&fault, n)
                .with_finish(Finish::ExactWords)
                .decode(&mut Json::from_str(&text));
            assert!(matches!(r,Err(BitDecodeError::Storage{step:s,..}) if s==step));
            assert_eq!(fault.requests_seen(), fail);
            assert_eq!((a.live(), a.mismatches()), (0, 0));
        }
        let keep = BitVecDeserializeSeed::bounded(&a, n)
            .decode(&mut Json::from_str(&text))
            .expect("keep");
        let exact = BitVecDeserializeSeed::bounded(&a, n)
            .with_finish(Finish::ExactWords)
            .decode(&mut Json::from_str(&text))
            .expect("shrink");
        assert!(keep.requested_bytes() > exact.requested_bytes());
        assert_eq!(exact.granted_bytes(), n / 8);
        drop((keep, exact));
        // A surplus field must win over a would-be failing finish.
        let fault = FaultInjectingAllocator::new(&a, NonZeroUsize::new(3));
        let text = format!("[{version},{n},{payload},0]");
        assert!(matches!(
            BitVecDeserializeSeed::unbounded(&fault)
                .with_finish(Finish::ExactWords)
                .decode(&mut Json::from_str(&text)),
            Err(BitDecodeError::Wire(BitWireFault::ExtraField))
        ));
        assert_eq!(fault.requests_seen(), 2);
        assert_eq!((a.live(), a.mismatches()), (0, 0));
    }
}

#[test]
fn materialized_v2_issues_once_with_exact_policy_and_rejects_before_issuance_on_limit() {
    let a = GrantRecorder::<_, 4>::new(HostSystem);
    // Two fully present payload bytes; grow asks for four words, so exact finish
    // can require a second issue. Under minimum + exact, finish is a no-op.
    let cbor = [0x83, 2, 9, 0x42, 255, 1];
    for (nth, want) in [(1, DecodeStep::Payload), (2, DecodeStep::Finish)] {
        let fault = FaultInjectingAllocator::new(&a, NonZeroUsize::new(nth));
        let r = BitVecDeserializeSeed::bounded(&fault, 9)
            .with_finish(Finish::ExactWords)
            .decode(&mut Cbor::from_slice(&cbor));
        assert!(matches!(r, Err(BitDecodeError::Storage { step, .. }) if step == want));
        assert_eq!(fault.requests_seen(), nth);
        assert_eq!((a.live(), a.mismatches()), (0, 0));
    }
    let monitor = FaultInjectingAllocator::new(&a, NonZeroUsize::new(2));
    let exact = BitVecDeserializeSeed::bounded(&monitor, 9)
        .with_policy(ReservePolicy::exact())
        .with_finish(Finish::ExactWords)
        .decode(&mut Cbor::from_slice(&cbor))
        .expect("no redundant exact reissue");
    assert_eq!(monitor.requests_seen(), 1);
    assert_eq!(exact.requested_bytes(), size_of::<usize>());
    assert_eq!(exact.granted_bytes(), exact.requested_bytes());
    drop(exact);
    let bytes = vec![255u8; 1024];
    let json_payload = to_string(&bytes).expect("fixture");
    for v in [1, 2] {
        let text = format!("[{v},8192,{json_payload}]");
        let r = BitVecDeserializeSeed::bounded(&monitor, 8191).decode(&mut Json::from_str(&text));
        assert!(matches!(
            r,
            Err(BitDecodeError::Wire(BitWireFault::LimitExceeded {
                bits: 8192,
                max_bits: 8191
            }))
        ));
        assert_eq!(monitor.requests_seen(), 1);
    }
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}
