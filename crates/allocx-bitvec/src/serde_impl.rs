//! Portable v1 representation: (version, bit length, sequence of LSB-first octets).
use crate::BitVec;
use allocx_core::Release;
use allocx_vec::Vec;
use core::{
    fmt::{self, Formatter},
    mem::size_of,
};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{DeserializeSeed, Error as DeError, SeqAccess, Visitor},
    ser::{Error as SerError, SerializeSeq, SerializeTuple},
};

const VERSION: u8 = 1;

struct Extra;

struct Payload<A> {
    allocator: A,
    len: usize,
}

struct Octets<'a, A: Release>(&'a BitVec<A>);

impl<A: Release> Serialize for Octets<'_, A> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let bits = self.0;
        let octets = bits
            .words
            .as_slice()
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .take(bits.len().div_ceil(8));
        // An exact length is required by formats without an indefinite-size sequence.
        let mut seq = s.serialize_seq(Some(bits.len().div_ceil(8)))?;
        for byte in octets {
            seq.serialize_element(&byte)?;
        }
        seq.end()
    }
}

/// Decodes a compact, platform-independent bit sequence in the caller's domain.
pub struct BitVecDeserializeSeed<A> {
    allocator: A,
    max_bits: usize,
}

impl<A> BitVecDeserializeSeed<A> {
    /// Uses this allocator; an input length alone never triggers an allocation.
    pub const fn new(allocator: A) -> Self {
        Self {
            allocator,
            max_bits: usize::MAX,
        }
    }

    /// Rejects declared lengths above this logical limit before reading the payload.
    pub const fn with_bit_limit(mut self, max_bits: usize) -> Self {
        self.max_bits = max_bits;
        self
    }
}

impl<'de, A: Release> DeserializeSeed<'de> for BitVecDeserializeSeed<A> {
    type Value = BitVec<A>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_tuple(3, self)
    }
}

impl<'de, A: Release> Visitor<'de> for BitVecDeserializeSeed<A> {
    type Value = BitVec<A>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("(version 1, bit length, LSB-first octets)")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut input: I) -> Result<Self::Value, I::Error> {
        if input.next_element::<u8>()? != Some(VERSION) {
            return Err(I::Error::custom("missing or unsupported BitVec version"));
        }
        let len = input
            .next_element::<u64>()?
            .ok_or_else(|| I::Error::custom("missing BitVec length"))?;
        let len = usize::try_from(len)
            .map_err(|_| I::Error::custom("BitVec length exceeds target usize"))?;
        if len > self.max_bits {
            return Err(I::Error::custom("BitVec bit limit exceeded"));
        }
        let bits = input
            .next_element_seed(Payload {
                allocator: self.allocator,
                len,
            })?
            .ok_or_else(|| I::Error::custom("missing BitVec octets"))?;
        input.next_element::<Extra>()?;
        Ok(bits)
    }
}

impl<'de> Deserialize<'de> for Extra {
    fn deserialize<D: Deserializer<'de>>(_: D) -> Result<Self, D::Error> {
        Err(D::Error::custom("surplus BitVec input"))
    }
}

impl<'de, A: Release> DeserializeSeed<'de> for Payload<A> {
    type Value = BitVec<A>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de, A: Release> Visitor<'de> for Payload<A> {
    type Value = BitVec<A>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("exactly ceil(bit length / 8) octets")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut input: I) -> Result<Self::Value, I::Error> {
        let count = self.len.div_ceil(8);
        let tail = self.len % 8;
        let mut words = Vec::new_in(self.allocator);
        let mut word = 0usize;
        for i in 0..count {
            let b = input
                .next_element::<u8>()?
                .ok_or_else(|| I::Error::custom("truncated BitVec octets"))?;
            if i + 1 == count && tail != 0 && b >> tail != 0 {
                return Err(I::Error::custom("nonzero BitVec padding"));
            }
            let offset = i % size_of::<usize>();
            word |= usize::from(b) << (8 * offset);
            if offset + 1 == size_of::<usize>() || i + 1 == count {
                words
                    .try_push(word)
                    .map_err(|e| I::Error::custom(e.error()))?;
                word = 0;
            }
        }
        input.next_element::<Extra>()?;
        Ok(BitVec {
            words,
            len: self.len,
        })
    }
}

pub(super) struct WireV1<'a, A: Release>(&'a BitVec<A>);

impl<'a, A: Release> WireV1<'a, A> {
    pub(super) fn new(bits: &'a BitVec<A>) -> Self {
        Self(bits)
    }
}

impl<A: Release> Serialize for WireV1<'_, A> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let bits = self.0;
        let len = u64::try_from(bits.len()).map_err(S::Error::custom)?;
        let mut tuple = s.serialize_tuple(3)?;
        tuple.serialize_element(&VERSION)?;
        tuple.serialize_element(&len)?;
        tuple.serialize_element(&Octets(bits))?;
        tuple.end()
    }
}
