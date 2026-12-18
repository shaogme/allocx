//! Only logical contents cross the wire. Seeds do not trust size hints or
//! invent allocator identities.
use core::{
    fmt::{self, Formatter},
    marker::PhantomData,
};

use allocx_core::Release;
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeSeed, Error, MapAccess, SeqAccess, Visitor},
};

use crate::{BPlus, BTreeMap, BTreeSet, Backend};

/// Decodes the logical key/value pairs into a BTreeMap in the caller's domain.
pub struct BTreeMapDeserializeSeed<K, V, A, B = BPlus> {
    allocator: A,
    marker: PhantomData<fn(K, V) -> B>,
}

impl<K, V, A, B> BTreeMapDeserializeSeed<K, V, A, B> {
    /// Uses this allocator for all storage owned by the result.
    pub const fn new(allocator: A) -> Self {
        Self {
            allocator,
            marker: PhantomData,
        }
    }
}

impl<'de, K, V, A, B> DeserializeSeed<'de> for BTreeMapDeserializeSeed<K, V, A, B>
where
    A: Release,
    B: Backend,
    K: Ord + Deserialize<'de>,
    V: Deserialize<'de>,
{
    type Value = BTreeMap<K, V, A, B>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de, K, V, A, B> Visitor<'de> for BTreeMapDeserializeSeed<K, V, A, B>
where
    A: Release,
    B: Backend,
    K: Ord + Deserialize<'de>,
    V: Deserialize<'de>,
{
    type Value = BTreeMap<K, V, A, B>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("a map")
    }

    fn visit_map<In: MapAccess<'de>>(self, mut input: In) -> Result<Self::Value, In::Error> {
        let mut out = BTreeMap::with_backend_in(self.allocator);
        while let Some((key, value)) = input.next_entry()? {
            out.try_insert(key, value)
                .map_err(|e| In::Error::custom(e.error()))?;
        }
        Ok(out)
    }
}

/// Decodes the logical elements into a BTreeSet in the caller's domain.
pub struct BTreeSetDeserializeSeed<K, A, B = BPlus> {
    allocator: A,
    marker: PhantomData<fn(K) -> B>,
}

impl<K, A, B> BTreeSetDeserializeSeed<K, A, B> {
    /// Uses this allocator for all storage owned by the result.
    pub const fn new(allocator: A) -> Self {
        Self {
            allocator,
            marker: PhantomData,
        }
    }
}

impl<'de, K, A, B> DeserializeSeed<'de> for BTreeSetDeserializeSeed<K, A, B>
where
    A: Release,
    B: Backend,
    K: Ord + Deserialize<'de>,
{
    type Value = BTreeSet<K, A, B>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de, K, A, B> Visitor<'de> for BTreeSetDeserializeSeed<K, A, B>
where
    A: Release,
    B: Backend,
    K: Ord + Deserialize<'de>,
{
    type Value = BTreeSet<K, A, B>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("a sequence")
    }

    fn visit_seq<In: SeqAccess<'de>>(self, mut input: In) -> Result<Self::Value, In::Error> {
        let mut out = BTreeSet::with_backend_in(self.allocator);
        while let Some(value) = input.next_element()? {
            out.try_insert(value)
                .map_err(|e| In::Error::custom(e.error()))?;
        }
        Ok(out)
    }
}
