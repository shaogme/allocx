//! Only logical values are serialized. Seeds select resources and never reserve from a size hint.
use crate::{Entry, IndexMap, IndexSet, SetInsertOutcome};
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

fn read_limited<'de, I: SeqAccess<'de>, T: Deserialize<'de>>(
    input: &mut I,
    limit: usize,
    mut apply: impl FnMut(T) -> Result<(), I::Error>,
) -> Result<(), I::Error> {
    for _ in 0..limit {
        match input.next_element()? {
            Some(item) => apply(item)?,
            None => return Ok(()),
        }
    }
    input.next_element::<Excess>()?;
    Ok(())
}

/// Decodes a rank-ordered sequence of key/value pairs, using caller-selected resources.
/// Keys need not be strings. Equivalent pairs keep their first key and rank but their last value,
/// unless [`Self::reject_duplicates`] is selected.
pub struct IndexMapDeserializeSeed<K, V, A, S> {
    allocator: A,
    builder: S,
    max_items: usize,
    strict: bool,
    marker: PhantomData<fn(K, V)>,
}

impl<K, V, A, S> IndexMapDeserializeSeed<K, V, A, S> {
    /// Selects the allocator and the hash builder for the result. Nothing is allocated yet.
    pub const fn with_hasher_in(builder: S, allocator: A) -> Self {
        Self {
            allocator,
            builder,
            max_items: usize::MAX,
            strict: false,
            marker: PhantomData,
        }
    }

    /// Caps the number of input items, including duplicates. Does not cap resources used by user payloads.
    pub const fn with_item_limit(mut self, max_items: usize) -> Self {
        self.max_items = max_items;
        self
    }

    /// Rejects the second equivalent key instead of accepting duplicate input.
    /// This does not change the input item limit or the encoded shape.
    pub const fn reject_duplicates(mut self) -> Self {
        self.strict = true;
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
        read_limited(&mut input, self.max_items, |(key, value): (K, V)| {
            if self.strict {
                match out
                    .try_entry(key)
                    .map_err(|e| I::Error::custom(e.error()))?
                {
                    Entry::Occupied(_) => {
                        return Err(I::Error::custom("duplicate ordered-map key"));
                    }
                    Entry::Vacant(entry) => {
                        entry.insert(value);
                    }
                }
            } else {
                out.try_insert(key, value)
                    .map_err(|e| I::Error::custom(e.error()))?;
            }
            Ok(())
        })?;
        Ok(out)
    }
}

/// Decodes a rank-ordered sequence of keys, using caller-selected resources.
/// Normally the first equivalent representative wins. [`Self::reject_duplicates`] rejects repeats.
pub struct IndexSetDeserializeSeed<K, A, S> {
    allocator: A,
    builder: S,
    max_items: usize,
    strict: bool,
    marker: PhantomData<fn(K)>,
}

impl<K, A, S> IndexSetDeserializeSeed<K, A, S> {
    /// Selects the allocator and the hash builder for the result. Nothing is allocated yet.
    pub const fn with_hasher_in(builder: S, allocator: A) -> Self {
        Self {
            allocator,
            builder,
            max_items: usize::MAX,
            strict: false,
            marker: PhantomData,
        }
    }

    /// Caps the number of input items, including duplicates. Does not cap resources used by user payloads.
    pub const fn with_item_limit(mut self, max_items: usize) -> Self {
        self.max_items = max_items;
        self
    }

    /// Rejects the second equivalent key instead of accepting duplicate input.
    /// This does not change the input item limit or the encoded shape.
    pub const fn reject_duplicates(mut self) -> Self {
        self.strict = true;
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
        read_limited(&mut input, self.max_items, |key: K| {
            let outcome = out
                .try_insert(key)
                .map_err(|e| I::Error::custom(e.error()))?;
            if self.strict && matches!(outcome, SetInsertOutcome::Present { .. }) {
                return Err(I::Error::custom("duplicate ordered-set key"));
            }
            Ok(())
        })?;
        Ok(out)
    }
}
