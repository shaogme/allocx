//! V1 transports the live values, not their original keys, generations or table role.
use core::{
    fmt::{self, Formatter},
    marker::PhantomData,
};

use allocx_core::Release;
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{DeserializeSeed, Error, SeqAccess, Visitor},
    ser::{SerializeSeq, SerializeTuple},
};

use crate::{MapKey, SlotKey, SlotMap};

/// A borrowed, versioned snapshot of the live values of a slot map.
pub struct SlotMapValuesSnapshot<'a, T, A: Release, K: MapKey = SlotKey> {
    map: &'a SlotMap<T, A, K>,
}

struct Values<'a, T, A: Release, K: MapKey>(&'a SlotMap<T, A, K>);

/// Rebuilds into a caller-owned domain, issuing keys in the new table only.
pub struct SlotMapValuesSeed<T, A, K: MapKey = SlotKey> {
    allocator: A,
    max_values: usize,
    marker: PhantomData<fn() -> (T, K)>,
}

struct Build<T, A, K: MapKey>(SlotMapValuesSeed<T, A, K>);

struct Excess;

impl<'a, T, A: Release, K: MapKey> SlotMapValuesSnapshot<'a, T, A, K> {
    pub(super) const fn new(map: &'a SlotMap<T, A, K>) -> Self {
        Self { map }
    }
}

impl<T: Serialize, A: Release, K: MapKey> Serialize for SlotMapValuesSnapshot<'_, T, A, K> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut tuple = s.serialize_tuple(2)?;
        tuple.serialize_element(&1u8)?;
        tuple.serialize_element(&Values(self.map))?;
        tuple.end()
    }
}

impl<T: Serialize, A: Release, K: MapKey> Serialize for Values<'_, T, A, K> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(self.0.len()))?;
        for v in self.0.values() {
            seq.serialize_element(v)?;
        }
        seq.end()
    }
}

impl<T, A, K: MapKey> SlotMapValuesSeed<T, A, K> {
    /// Selects the destination domain and the destination key type.
    pub const fn with_key_in(allocator: A) -> Self {
        Self {
            allocator,
            max_values: usize::MAX,
            marker: PhantomData,
        }
    }

    /// Limits actual incoming values; does not cap storage used by custom payloads.
    pub const fn with_max_values(mut self, max: usize) -> Self {
        self.max_values = max;
        self
    }
}

impl<'de, T: Deserialize<'de>, A: Release, K: MapKey> DeserializeSeed<'de>
    for SlotMapValuesSeed<T, A, K>
{
    type Value = SlotMap<T, A, K>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_tuple(2, self)
    }
}

impl<'de, T: Deserialize<'de>, A: Release, K: MapKey> Visitor<'de> for SlotMapValuesSeed<T, A, K> {
    type Value = SlotMap<T, A, K>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("a v1 live-value snapshot")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut s: I) -> Result<Self::Value, I::Error> {
        match s.next_element::<u8>()? {
            Some(1) => {}
            _ => return Err(I::Error::custom("expected slot map snapshot version 1")),
        }
        s.next_element_seed(Build(self))?
            .ok_or_else(|| I::Error::custom("missing live values"))
    }
}

impl<'de, T: Deserialize<'de>, A: Release, K: MapKey> DeserializeSeed<'de> for Build<T, A, K> {
    type Value = SlotMap<T, A, K>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de, T: Deserialize<'de>, A: Release, K: MapKey> Visitor<'de> for Build<T, A, K> {
    type Value = SlotMap<T, A, K>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("live values")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut s: I) -> Result<Self::Value, I::Error> {
        let mut out = SlotMap::with_key_in(self.0.allocator);
        while out.len() < self.0.max_values {
            let Some(v) = s.next_element()? else {
                return Ok(out);
            };
            out.try_insert(v).map_err(|e| I::Error::custom(e.error()))?;
        }
        s.next_element_seed(Excess)?;
        Ok(out)
    }
}

impl<'de> DeserializeSeed<'de> for Excess {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, _: D) -> Result<Self::Value, D::Error> {
        Err(D::Error::custom("slot map value limit exceeded"))
    }
}
