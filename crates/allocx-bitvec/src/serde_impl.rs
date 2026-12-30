//! Default v1 sequence and explicit v2 bytes, both in portable LSB0 order.
mod fault;

pub use fault::{BitDecodeError, BitWireFault, DecodeStep, Finish};

use crate::{BitBytesError, BitVec, ReservePolicy};
use allocx_core::Release;
use allocx_vec::Vec;
use core::{
    fmt::{self, Formatter},
    mem::size_of,
};
use fault::FaultSlot;
use serde::{
    Deserializer, Serialize, Serializer,
    de::{DeserializeSeed, Error as DeError, SeqAccess, Visitor},
    ser::{Error as SerError, SerializeSeq, SerializeTuple},
};

const V1: u8 = 1;
const V2: u8 = 2;

/// Decodes either wire version into the caller's allocation domain.
/// The limit covers logical bits, not the format parser's own resource use.
/// Check the format's end-of-document condition separately where required.
pub struct BitVecDeserializeSeed<A> {
    allocator: A,
    max_bits: usize,
    policy: ReservePolicy,
    finish: Finish,
}

struct Envelope<'s, A> {
    seed: BitVecDeserializeSeed<A>,
    slot: &'s mut FaultSlot,
}

struct Payload<'s, A> {
    allocator: A,
    policy: ReservePolicy,
    len: usize,
    version: u8,
    slot: &'s mut FaultSlot,
}

struct Extra<'s> {
    slot: &'s mut FaultSlot,
    fault: BitWireFault,
}

struct Octets<'a, A: Release>(&'a BitVec<A>);

pub(super) struct WireV1<'a, A: Release>(&'a BitVec<A>);

struct Bytes<'a>(&'a [u8]);

/// Serializes a borrowed, canonical LSB0 workspace as a v2 byte string.
/// Unlike the default v1 representation, this explicitly uses Serde's bytes data model.
pub struct BitWireV2<'s> {
    len: usize,
    bytes: &'s [u8],
}

impl<A> BitVecDeserializeSeed<A> {
    /// Limits logical bits before reading the payload. Defaults to growing storage and keeping it.
    pub const fn bounded(allocator: A, max_bits: usize) -> Self {
        Self {
            allocator,
            max_bits,
            policy: ReservePolicy::grow(),
            finish: Finish::Keep,
        }
    }

    /// Accepts any representable length. A header or sequence hint by itself never issues a block.
    pub const fn unbounded(allocator: A) -> Self {
        Self::bounded(allocator, usize::MAX)
    }

    /// Selects the growth and authorization policy for each new payload allocation.
    #[must_use]
    pub const fn with_policy(mut self, policy: ReservePolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Selects whether to require an exact final allocation.
    #[must_use]
    pub const fn with_finish(mut self, finish: Finish) -> Self {
        self.finish = finish;
        self
    }
}

impl<A: Release> BitVecDeserializeSeed<A> {
    /// Like `DeserializeSeed::deserialize`, but preserves the first wire or storage fault.
    /// Native format errors remain intact; a failed reader need not be positioned for retry.
    pub fn decode<'de, D: Deserializer<'de>>(
        self,
        d: D,
    ) -> Result<BitVec<A>, BitDecodeError<D::Error>> {
        let mut slot = FaultSlot::default();
        let parsed = d.deserialize_tuple(
            3,
            Envelope {
                seed: self,
                slot: &mut slot,
            },
        );
        slot.classify(parsed)
    }
}

impl<'de, A: Release> DeserializeSeed<'de> for BitVecDeserializeSeed<A> {
    type Value = BitVec<A>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_tuple(
            3,
            Envelope {
                seed: self,
                slot: &mut FaultSlot::default(),
            },
        )
    }
}

impl<'de, A: Release> Visitor<'de> for Envelope<'_, A> {
    type Value = BitVec<A>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("(version 1 or 2, bit length, LSB-first octets)")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut input: I) -> Result<Self::Value, I::Error> {
        let slot = self.slot;
        let version = input
            .next_element::<u8>()?
            .ok_or_else(|| slot.wire(BitWireFault::MissingVersion))?;
        if !matches!(version, V1 | V2) {
            return Err(slot.wire(BitWireFault::UnsupportedVersion(version)));
        }
        let raw_len = input
            .next_element::<u64>()?
            .ok_or_else(|| slot.wire(BitWireFault::MissingLength))?;
        let len = usize::try_from(raw_len)
            .map_err(|_| slot.wire(BitWireFault::LengthOverflow(raw_len)))?;
        if len > self.seed.max_bits {
            return Err(slot.wire(BitWireFault::LimitExceeded {
                bits: len,
                max_bits: self.seed.max_bits,
            }));
        }
        let mut bits = input
            .next_element_seed(Payload {
                allocator: self.seed.allocator,
                policy: self.seed.policy,
                len,
                version,
                slot,
            })?
            .ok_or_else(|| slot.wire(BitWireFault::MissingPayload))?;
        input.next_element_seed(Extra {
            slot,
            fault: BitWireFault::ExtraField,
        })?;
        if self.seed.finish == Finish::ExactWords {
            bits.try_shrink_to_exact_words()
                .map_err(|e| slot.storage(DecodeStep::Finish, e))?;
        }
        Ok(bits)
    }
}

impl<'de> DeserializeSeed<'de> for Extra<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, _: D) -> Result<(), D::Error> {
        Err(self.slot.wire(self.fault))
    }
}

impl<'de, A: Release> DeserializeSeed<'de> for Payload<'_, A> {
    type Value = BitVec<A>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        if self.version == V2 {
            d.deserialize_bytes(self)
        } else {
            d.deserialize_seq(self)
        }
    }
}

impl<'de, A: Release> Visitor<'de> for Payload<'_, A> {
    type Value = BitVec<A>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("exactly ceil(bit length / 8) octets")
    }

    fn visit_bytes<E: DeError>(self, bytes: &[u8]) -> Result<Self::Value, E> {
        if self.version != V2 {
            return Err(E::custom(
                "BitVec v1 expects an octet sequence, not a byte string",
            ));
        }
        BitVec::try_from_lsb0_bytes_with_policy_in(bytes, self.len, self.allocator, self.policy)
            .map_err(|error| match error {
                BitBytesError::Length(_) if bytes.len() < self.len.div_ceil(8) => {
                    self.slot.wire(BitWireFault::ShortPayload)
                }
                BitBytesError::Length(_) => self.slot.wire(BitWireFault::LongPayload),
                BitBytesError::NonZeroPadding => self.slot.wire(BitWireFault::NonZeroPadding),
                BitBytesError::Reserve(e) => self.slot.storage(DecodeStep::Payload, e),
            })
    }

    fn visit_borrowed_bytes<E: DeError>(self, bytes: &'de [u8]) -> Result<Self::Value, E> {
        self.visit_bytes(bytes)
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut input: I) -> Result<Self::Value, I::Error> {
        let mut remaining = self.len;
        let mut words = Vec::new_in(self.allocator);
        while remaining != 0 {
            let bits = remaining.min(usize::BITS as usize);
            let mut bytes = [0u8; size_of::<usize>()];
            read_octets(&mut bytes[..bits.div_ceil(8)], &mut input, self.slot)?;
            let word = usize::from_le_bytes(bytes);
            if bits < usize::BITS as usize && word >> bits != 0 {
                return Err(self.slot.wire(BitWireFault::NonZeroPadding));
            }
            if let Err(word) = words.try_push_reserved(word) {
                grow_word(&mut words, word, self.policy, self.slot)?;
            }
            remaining -= bits;
        }
        input.next_element_seed(Extra {
            slot: self.slot,
            fault: BitWireFault::LongPayload,
        })?;
        Ok(BitVec {
            words,
            len: self.len,
        })
    }
}

#[inline]
fn read_octets<'de, I: SeqAccess<'de>>(
    bytes: &mut [u8],
    input: &mut I,
    slot: &mut FaultSlot,
) -> Result<(), I::Error> {
    for byte in bytes {
        *byte = input
            .next_element::<u8>()?
            .ok_or_else(|| slot.wire(BitWireFault::ShortPayload))?;
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn grow_word<E: DeError, A: Release>(
    words: &mut Vec<usize, A>,
    word: usize,
    policy: ReservePolicy,
    slot: &mut FaultSlot,
) -> Result<(), E> {
    words
        .try_reserve_with(1, policy)
        .map_err(|e| slot.storage(DecodeStep::Payload, e))?;
    words.try_push_reserved(word).expect("one reserved word");
    Ok(())
}

impl<A: Release> Serialize for Octets<'_, A> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let bits = self.0;
        let count = bits.len().div_ceil(8);
        let mut seq = s.serialize_seq(Some(count))?;
        let (full, tail) = bits.words.as_slice().split_at(count / size_of::<usize>());
        for word in full {
            for byte in word.to_le_bytes() {
                seq.serialize_element(&byte)?;
            }
        }
        if let Some(word) = tail.first() {
            for byte in &word.to_le_bytes()[..count % size_of::<usize>()] {
                seq.serialize_element(byte)?;
            }
        }
        seq.end()
    }
}

impl<'a, A: Release> WireV1<'a, A> {
    pub(super) fn new(bits: &'a BitVec<A>) -> Self {
        Self(bits)
    }
}

impl<A: Release> Serialize for WireV1<'_, A> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let len = u64::try_from(self.0.len()).map_err(S::Error::custom)?;
        let mut tuple = s.serialize_tuple(3)?;
        tuple.serialize_element(&V1)?;
        tuple.serialize_element(&len)?;
        tuple.serialize_element(&Octets(self.0))?;
        tuple.end()
    }
}

impl Serialize for Bytes<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(self.0)
    }
}

impl<'s> BitWireV2<'s> {
    pub(super) const fn new(len: usize, bytes: &'s [u8]) -> Self {
        Self { len, bytes }
    }
}

impl Serialize for BitWireV2<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let len = u64::try_from(self.len).map_err(S::Error::custom)?;
        let mut tuple = s.serialize_tuple(3)?;
        tuple.serialize_element(&V2)?;
        tuple.serialize_element(&len)?;
        tuple.serialize_element(&Bytes(self.bytes))?;
        tuple.end()
    }
}
