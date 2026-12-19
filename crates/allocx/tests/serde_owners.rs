#![cfg(all(feature = "serde", feature = "cow", feature = "rc"))]

#[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
use allocx::arc::{Arc, ArcValueSeed};

use allocx::{
    cow::{Cow, CowSliceOwnedSeed, CowStrOwnedSeed},
    rc::{Rc, RcValueSeed},
};
use allocx_testkit::{FaultInjectingAllocator, GrantRecorder, ModelAllocator, ModelConfig};
use core::{
    num::NonZeroUsize,
    ptr,
    sync::atomic::{AtomicUsize, Ordering},
};
use serde::{
    Deserialize, Deserializer,
    de::{
        DeserializeSeed, Error as SerdeError,
        value::{Error, SeqDeserializer, U16Deserializer},
    },
};
use serde_json::{Deserializer as Json, to_string};
use serde_test::{Token, assert_ser_tokens};
use std::panic::{AssertUnwindSafe, catch_unwind};

fn model() -> GrantRecorder<ModelAllocator, 64> {
    GrantRecorder::new(
        ModelAllocator::new(ModelConfig {
            region_bytes: 1 << 16,
            max_alignment: 64,
            max_metadata_records: 64,
        })
        .expect("model"),
    )
}

#[test]
fn cow_never_borrows_deserializer_scratch() {
    let a = model();
    let text = {
        let input = String::from(r#""a\u4e16""#);
        CowStrOwnedSeed::new(&a)
            .with_max_bytes(4)
            .deserialize(&mut Json::from_str(&input))
            .expect("valid test fixture")
    };
    assert!(text.is_owned());
    assert_eq!(&*text, "a世");
    assert_ser_tokens(&text, &[Token::Str("a世")]);
    assert_ser_tokens(&Cow::borrowed("a世", &a), &[Token::Str("a世")]);
    drop(text);
    assert!(
        CowStrOwnedSeed::new(&a)
            .with_max_bytes(3)
            .deserialize(&mut Json::from_str(r#""a世""#))
            .is_err()
    );
    assert_eq!(a.live(), 0);

    let x = CowSliceOwnedSeed::<u8, _>::new(&a)
        .with_max_items(2)
        .deserialize(SeqDeserializer::<_, Error>::new([4_u8, 7].into_iter()))
        .expect("valid test fixture");
    assert!(x.is_owned());
    assert_eq!(&*x, &[4, 7]);
    assert_ser_tokens(
        &x,
        &[
            Token::Seq { len: Some(2) },
            Token::U8(4),
            Token::U8(7),
            Token::SeqEnd,
        ],
    );
    drop(x);
    assert!(
        CowSliceOwnedSeed::<u8, _>::new(&a)
            .with_max_items(1)
            .deserialize(SeqDeserializer::<_, Error>::new([4_u8, 7].into_iter()))
            .is_err()
    );
    assert!(
        CowSliceOwnedSeed::<u8, _>::new(&a)
            .deserialize(&mut Json::from_str("[1,false]"))
            .is_err()
    );
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}

#[test]
fn each_decode_issues_a_distinct_strong_ticket() {
    let a = model();
    let r = RcValueSeed::<u16, _>::new(&a)
        .deserialize(U16Deserializer::<Error>::new(27))
        .expect("valid test fixture");
    let s = RcValueSeed::<u16, _>::new(&a)
        .deserialize(U16Deserializer::<Error>::new(27))
        .expect("valid test fixture");
    assert!(!ptr::eq(r.get(), s.get()));
    assert_ser_tokens(r.as_serde_value(), &[Token::U16(27)]);
    assert_eq!(Rc::strong_count(&r), 1);
    assert_eq!(
        to_string(s.as_serde_value()).expect("valid test fixture"),
        "27"
    );
    drop((r, s));
    #[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
    {
        let r = ArcValueSeed::<u16, _>::new(&a)
            .deserialize(U16Deserializer::<Error>::new(27))
            .expect("valid test fixture");
        let s = ArcValueSeed::<u16, _>::new(&a)
            .deserialize(U16Deserializer::<Error>::new(27))
            .expect("valid test fixture");
        assert!(!ptr::eq(r.get(), s.get()));
        assert_eq!(Arc::strong_count(&r), 1);
        assert_ser_tokens(r.as_serde_value(), &[Token::U16(27)]);
    }
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}

#[test]
fn rejected_value_or_control_block_leaves_no_live_ticket() {
    let a = model();
    let refuse = || FaultInjectingAllocator::new(&a, NonZeroUsize::new(1));
    assert!(
        CowStrOwnedSeed::new(&refuse())
            .deserialize(&mut Json::from_str(r#""text""#))
            .is_err()
    );
    assert!(
        CowSliceOwnedSeed::<u8, _>::new(&refuse())
            .deserialize(&mut Json::from_str("[8]"))
            .is_err()
    );
    assert!(
        RcValueSeed::<u16, _>::new(refuse())
            .deserialize(U16Deserializer::<Error>::new(27))
            .is_err()
    );
    #[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
    assert!(
        ArcValueSeed::<u16, _>::new(refuse())
            .deserialize(U16Deserializer::<Error>::new(27))
            .is_err()
    );
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}

static DECODED_DROPS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone)]
struct Payload(u8);

// Simulate a user callback that unwinds independently of a recoverable decoder error.
fn abort_callback_for_test() -> ! {
    panic!("test payload callback")
}

impl Drop for Payload {
    fn drop(&mut self) {
        DECODED_DROPS.fetch_add(usize::from(self.0), Ordering::Relaxed);
    }
}

impl<'de> Deserialize<'de> for Payload {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = u8::deserialize(d)?;
        match value {
            254 => abort_callback_for_test(),
            255 => Err(D::Error::custom("test payload rejected")),
            byte => Ok(Self(byte)),
        }
    }
}

#[test]
fn errors_and_unwind_drop_the_staged_payload_once() {
    let a = model();
    let reject = || FaultInjectingAllocator::new(&a, NonZeroUsize::new(1));
    let current = || DECODED_DROPS.swap(0, Ordering::Relaxed);
    assert_eq!(current(), 0);
    assert!(
        RcValueSeed::<Payload, _>::new(reject())
            .deserialize(&mut Json::from_str("3"))
            .is_err()
    );
    assert_eq!(current(), 3);
    #[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
    {
        assert!(
            ArcValueSeed::<Payload, _>::new(reject())
                .deserialize(&mut Json::from_str("5"))
                .is_err()
        );
        assert_eq!(current(), 5);
    }
    let seed = || CowSliceOwnedSeed::<Payload, _>::new(&a);
    assert!(
        seed()
            .deserialize(&mut Json::from_str("[3,5,255]"))
            .is_err()
    );
    assert_eq!(current(), 8);
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _ = seed().deserialize(&mut Json::from_str("[3,5,254]"));
        }))
        .is_err()
    );
    assert_eq!(current(), 8);
    // The rejected extra item must not even invoke its deserializer.
    assert!(
        seed()
            .with_max_items(2)
            .deserialize(&mut Json::from_str("[3,5,254]"))
            .is_err()
    );
    assert_eq!(current(), 8);
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}
