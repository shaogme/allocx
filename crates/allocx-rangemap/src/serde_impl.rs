//! Only logical values are serialized. Seeds select resources and never reserve from a size hint.
use crate::{RangeMap, RangeSet};
use allocx_core::Release;
use core::{
    fmt::{self, Formatter},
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

/// Decodes an ordered sequence of canonical (start,end,value) triples, using caller-selected resources.
pub struct RangeMapDeserializeSeed<K, V, A> {
    allocator: A,
    max_items: usize,
    marker: PhantomData<fn(K, V)>,
}

impl<K, V, A> RangeMapDeserializeSeed<K, V, A> {
    /// Selects the allocator for the result. Nothing is allocated yet.
    pub const fn new(allocator: A) -> Self {
        Self {
            allocator,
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

impl<'de, K: Deserialize<'de> + Ord, V: Deserialize<'de> + Eq, A: Release> DeserializeSeed<'de>
    for RangeMapDeserializeSeed<K, V, A>
{
    type Value = RangeMap<K, V, A>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de, K: Deserialize<'de> + Ord, V: Deserialize<'de> + Eq, A: Release> Visitor<'de>
    for RangeMapDeserializeSeed<K, V, A>
{
    type Value = RangeMap<K, V, A>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("an ordered sequence of canonical (start,end,value) triples")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut input: I) -> Result<Self::Value, I::Error> {
        let mut out = RangeMap::new_in(self.allocator);
        for _ in 0..self.max_items {
            let Some((start, end, value)) = input.next_element::<(K, K, V)>()? else {
                return Ok(out);
            };
            out.try_append_canonical(start, end, value)
                .map_err(I::Error::custom)?;
        }
        input.next_element::<Excess>()?;
        Ok(out)
    }
}

/// Decodes an ordered sequence of disjoint, non-touching endpoint pairs, using caller-selected resources.
pub struct RangeSetDeserializeSeed<K, A> {
    allocator: A,
    max_items: usize,
    marker: PhantomData<fn(K)>,
}

impl<K, A> RangeSetDeserializeSeed<K, A> {
    /// Selects the allocator for the result. Nothing is allocated yet.
    pub const fn new(allocator: A) -> Self {
        Self {
            allocator,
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

impl<'de, K: Deserialize<'de> + Ord, A: Release> DeserializeSeed<'de>
    for RangeSetDeserializeSeed<K, A>
{
    type Value = RangeSet<K, A>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de, K: Deserialize<'de> + Ord, A: Release> Visitor<'de> for RangeSetDeserializeSeed<K, A> {
    type Value = RangeSet<K, A>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("an ordered sequence of disjoint, non-touching endpoint pairs")
    }

    fn visit_seq<I: SeqAccess<'de>>(self, mut input: I) -> Result<Self::Value, I::Error> {
        let mut out = RangeSet::new_in(self.allocator);
        for _ in 0..self.max_items {
            let Some((start, end)) = input.next_element::<(K, K)>()? else {
                return Ok(out);
            };
            out.try_append_canonical(start, end)
                .map_err(I::Error::custom)?;
        }
        input.next_element::<Excess>()?;
        Ok(out)
    }
}
