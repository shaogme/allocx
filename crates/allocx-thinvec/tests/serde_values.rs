#![cfg(feature = "serde")]
use allocx_bench::HostSystem;
use allocx_testkit::{FaultInjectingAllocator, GrantRecorder};
use allocx_thinvec::ThinVecDeserializeSeed;
use core::num::NonZeroUsize;
use serde::{
    Deserialize, Deserializer,
    de::{
        DeserializeSeed, IntoDeserializer, SeqAccess,
        value::{Error, SeqAccessDeserializer, U8Deserializer},
    },
};
use serde_json::Deserializer as Json;
use serde_test::{Token, assert_ser_tokens};
use std::{
    cell::Cell,
    panic::{AssertUnwindSafe, catch_unwind},
};

struct HugeHint(Option<u8>);

impl<'de> SeqAccess<'de> for HugeHint {
    type Error = Error;

    fn size_hint(&self) -> Option<usize> {
        Some(usize::MAX)
    }

    fn next_element_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<Option<S::Value>, Error> {
        self.0
            .take()
            .map(|b| {
                let d: U8Deserializer<Error> = b.into_deserializer();
                seed.deserialize(d)
            })
            .transpose()
    }
}

#[test]
fn sequence_wire_never_reserves_from_a_hint() {
    let domain = GrantRecorder::<_, 4>::new(HostSystem);
    let empty = ThinVecDeserializeSeed::<u8, _>::new(&domain)
        .deserialize(SeqAccessDeserializer::new(HugeHint(None)))
        .expect("valid fixture");
    assert!(empty.is_empty());
    assert_eq!(domain.generation(), 0);
    let output = ThinVecDeserializeSeed::<u8, _>::new(&domain)
        .with_item_limit(1)
        .deserialize(SeqAccessDeserializer::new(HugeHint(Some(2))))
        .expect("valid fixture");
    assert_eq!(output.as_slice(), &[2]);
    assert_ser_tokens(
        &output,
        &[Token::Seq { len: Some(1) }, Token::U8(2), Token::SeqEnd],
    );
    let zst = ThinVecDeserializeSeed::<(), _>::new(&domain)
        .deserialize(&mut Json::from_str("[null,null]"))
        .expect("valid fixture");
    assert_eq!(zst.len(), 2);
    drop((zst, output));
    assert_eq!((domain.live(), domain.mismatches()), (0, 0));
}

thread_local! {static LIVE:Cell<usize>=const{Cell::new(0)};}
struct Count(u32);

impl Drop for Count {
    fn drop(&mut self) {
        let _ = self.0;
        LIVE.set(LIVE.get() - 1)
    }
}

impl<'de> Deserialize<'de> for Count {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let x = u32::deserialize(d)?;
        if x == 99 {
            simulated_callback_panic()
        }
        LIVE.set(LIVE.get() + 1);
        Ok(Self(x))
    }
}

#[test]
fn refuses_and_unwinds_without_leaking_the_staged_prefix() {
    let domain = GrantRecorder::<_, 8>::new(HostSystem);
    let raw = "[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17]";
    for fail in [1, 2, usize::MAX] {
        let a = FaultInjectingAllocator::new(&domain, NonZeroUsize::new(fail));
        let r = ThinVecDeserializeSeed::<Count, _>::new(a).deserialize(&mut Json::from_str(raw));
        assert_eq!(r.is_err(), fail != usize::MAX);
        drop(r);
        assert_eq!([LIVE.get(), domain.live(), domain.mismatches()], [0; 3]);
    }
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            ThinVecDeserializeSeed::<Count, _>::new(&domain)
                .deserialize(&mut Json::from_str("[1,99]"))
        }))
        .is_err()
    );
    assert_eq!([LIVE.get(), domain.live(), domain.mismatches()], [0; 3]);
    assert!(
        ThinVecDeserializeSeed::<Count, _>::new(&domain)
            .with_item_limit(1)
            .deserialize(&mut Json::from_str("[1,99]"))
            .is_err()
    );
    assert_eq!(LIVE.get(), 0);
}

fn simulated_callback_panic() -> ! {
    panic!("user payload")
}
