//! Only logical values are serialized. Seeds select resources and never reserve from a size hint.
use crate::{IndexMap, IndexSet};
use allocx_core::Release;
use core::{
    fmt::{self, Formatter},
    hash::{BuildHasher, Hash},
    marker::PhantomData,
};
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeSeed, Error, SeqAccess, Visitor},
};

// At the caller's bound, test for sequence termination without decoding an extra payload.
struct Excess;

impl<'de> Deserialize<'de> for Excess {
    fn deserialize<D: Deserializer<'de>>(_: D) -> Result<Self, D::Error> {
        Err(D::Error::custom("input item limit exceeded"))
    }
}

/// Decodes a rank-ordered sequence of key/value pairs, using caller-selected resources.
pub struct IndexMapDeserializeSeed<K, V, A, S> {
    allocator: A,
    builder: S,
    max_items: usize,
    marker: PhantomData<fn(K, V)>,
}

impl<K, V, A, S> IndexMapDeserializeSeed<K, V, A, S> {
    /// Selects the allocator and the hash builder for the result. Nothing is allocated yet.
    pub const fn with_hasher_in(builder: S, allocator: A) -> Self {
        Self {
            allocator,
            builder,
            max_items: usize::MAX,
            marker: PhantomData,
        }
    }

    /// Caps the number of input items, including duplicates. Does not cap resources used by user payloads.
    pub const fn with_item_limit(mut self, max_items: usize) -> Self {
        self.max_items = max_items;
        self
    }
}

impl<'de, K: Deserialize<'de> + Hash + Eq, V: Deserialize<'de>, A: Release, S: BuildHasher>
    DeserializeSeed<'de> for IndexMapDeserializeSeed<K, V, A, S>
{
    type Value = IndexMap<K, V, A, S>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de, K: Deserialize<'de> + Hash + Eq, V: Deserialize<'de>, A: Release, S: BuildHasher>
    Visitor<'de> for IndexMapDeserializeSeed<K, V, A, S>
{
    type Value = IndexMap<K, V, A, S>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("a rank-ordered sequence of key/value pairs")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut input: I) -> Result<Self::Value, I::Error> {
        let mut out = IndexMap::with_hasher_in(self.builder, self.allocator);
        for _ in 0..self.max_items {
            let Some((key, value)) = input.next_element::<(K, V)>()? else {
                return Ok(out);
            };
            out.try_insert(key, value)
                .map_err(|e| I::Error::custom(e.error()))?;
        }
        input.next_element::<Excess>()?;
        Ok(out)
    }
}

/// Decodes a rank-ordered sequence of keys, using caller-selected resources.
pub struct IndexSetDeserializeSeed<K, A, S> {
    allocator: A,
    builder: S,
    max_items: usize,
    marker: PhantomData<fn(K)>,
}

impl<K, A, S> IndexSetDeserializeSeed<K, A, S> {
    /// Selects the allocator and the hash builder for the result. Nothing is allocated yet.
    pub const fn with_hasher_in(builder: S, allocator: A) -> Self {
        Self {
            allocator,
            builder,
            max_items: usize::MAX,
            marker: PhantomData,
        }
    }

    /// Caps the number of input items, including duplicates. Does not cap resources used by user payloads.
    pub const fn with_item_limit(mut self, max_items: usize) -> Self {
        self.max_items = max_items;
        self
    }
}

impl<'de, K: Deserialize<'de> + Hash + Eq, A: Release, S: BuildHasher> DeserializeSeed<'de>
    for IndexSetDeserializeSeed<K, A, S>
{
    type Value = IndexSet<K, A, S>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de, K: Deserialize<'de> + Hash + Eq, A: Release, S: BuildHasher> Visitor<'de>
    for IndexSetDeserializeSeed<K, A, S>
{
    type Value = IndexSet<K, A, S>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("a rank-ordered sequence of keys")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut input: I) -> Result<Self::Value, I::Error> {
        let mut out = IndexSet::with_hasher_in(self.builder, self.allocator);
        for _ in 0..self.max_items {
            let Some(key) = input.next_element::<K>()? else {
                return Ok(out);
            };
            out.try_insert(key)
                .map_err(|e| I::Error::custom(e.error()))?;
        }
        input.next_element::<Excess>()?;
        Ok(out)
    }
}
