#![cfg(feature = "serde")]
use allocx_bench::HostSystem;
use allocx_box::BoxDeserializeSeed;
use allocx_core::AllocError;
use allocx_testkit::{GrantFault, GrantRecorder};
use core::cell::Cell;
use serde::{Deserialize, Deserializer, de::DeserializeSeed};
use serde_json::Deserializer as Json;
use serde_test::{Token, assert_ser_tokens};

thread_local! {static DROPS:Cell<u32>=const {Cell::new(0)};}
struct Owned(i16);

impl Drop for Owned {
    fn drop(&mut self) {
        assert_eq!(self.0, 34);
        DROPS.set(DROPS.get() + 1)
    }
}

impl<'de> Deserialize<'de> for Owned {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        i16::deserialize(d).map(Self)
    }
}

#[test]
fn wire_is_only_the_sized_payload() {
    let a = GrantRecorder::<_, 2>::new(HostSystem);
    let v = BoxDeserializeSeed::<i16, _>::new(&a)
        .deserialize(&mut Json::from_str("34"))
        .expect("valid fixture");
    assert_ser_tokens(&v, &[Token::I16(34)]);
    drop(v);
    let before = a.generation();
    let z = BoxDeserializeSeed::<(), _>::new(&a)
        .deserialize(&mut Json::from_str("null"))
        .expect("valid fixture");
    assert_ser_tokens(&z, &[Token::Unit]);
    drop(z);
    assert_eq!(a.generation(), before);
    a.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
    DROPS.set(0);
    assert!(
        BoxDeserializeSeed::<Owned, _>::new(&a)
            .deserialize(&mut Json::from_str("34"))
            .is_err()
    );
    assert_eq!([DROPS.get() as usize, a.live(), a.mismatches()], [1, 0, 0]);
    assert!(
        BoxDeserializeSeed::<i16, _>::new(&a)
            .deserialize(&mut Json::from_str("null"))
            .is_err()
    );
    assert_eq!(a.generation(), before);
}
