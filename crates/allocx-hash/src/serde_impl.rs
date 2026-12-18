//! Only logical contents cross the wire. Seeds do not trust size hints or
//! invent allocator identities, hash builders or rebuild credits.
use core::{
    fmt::{self, Formatter},
    hash::{BuildHasher, Hash},
    marker::PhantomData,
};

use allocx_core::{BudgetPort, Rebuild, Release, Unmetered};
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeSeed, Error, MapAccess, SeqAccess, Visitor},
};

use crate::{Backend, HashMap, HashSet, Swiss};

/// Decodes the logical key/value pairs into a HashMap in the caller's domain.
pub struct HashMapDeserializeSeed<K, V, A, S, B = Swiss, P = Unmetered> {
    allocator: A,
    builder: S,
    budget: P,
    marker: PhantomData<fn(K, V) -> B>,
}

impl<K, V, A, S, B> HashMapDeserializeSeed<K, V, A, S, B> {
    /// Binds the supplied builder and allocator without charging a rebuild port.
    pub const fn with_hasher_in(builder: S, allocator: A) -> Self {
        Self::with_budget_in(builder, allocator, Unmetered)
    }
}

impl<K, V, A, S, B, P> HashMapDeserializeSeed<K, V, A, S, B, P> {
    /// Binds the exact builder, allocator and rebuild port for this result.
    pub const fn with_budget_in(builder: S, allocator: A, budget: P) -> Self {
        Self {
            allocator,
            builder,
            budget,
            marker: PhantomData,
        }
    }
}

impl<'de, K, V, A, S, B, P> DeserializeSeed<'de> for HashMapDeserializeSeed<K, V, A, S, B, P>
where
    A: Release,
    B: Backend<K>,
    P: BudgetPort<Rebuild>,
    S: BuildHasher,
    K: Eq + Hash + Deserialize<'de>,
    V: Deserialize<'de>,
{
    type Value = HashMap<K, V, A, S, B, P>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de, K, V, A, S, B, P> Visitor<'de> for HashMapDeserializeSeed<K, V, A, S, B, P>
where
    A: Release,
    B: Backend<K>,
    P: BudgetPort<Rebuild>,
    S: BuildHasher,
    K: Eq + Hash + Deserialize<'de>,
    V: Deserialize<'de>,
{
    type Value = HashMap<K, V, A, S, B, P>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("a map")
    }

    fn visit_map<In: MapAccess<'de>>(self, mut input: In) -> Result<Self::Value, In::Error> {
        let mut out = HashMap::with_budget_in(self.builder, self.allocator, self.budget);
        while let Some((key, value)) = input.next_entry()? {
            out.try_insert(key, value)
                .map_err(|e| In::Error::custom(e.error()))?;
        }
        Ok(out)
    }
}

/// Decodes the logical elements into a HashSet in the caller's domain.
pub struct HashSetDeserializeSeed<K, A, S, B = Swiss, P = Unmetered> {
    allocator: A,
    builder: S,
    budget: P,
    marker: PhantomData<fn(K) -> B>,
}

impl<K, A, S, B> HashSetDeserializeSeed<K, A, S, B> {
    /// Binds the supplied builder and allocator without charging a rebuild port.
    pub const fn with_hasher_in(builder: S, allocator: A) -> Self {
        Self::with_budget_in(builder, allocator, Unmetered)
    }
}

impl<K, A, S, B, P> HashSetDeserializeSeed<K, A, S, B, P> {
    /// Binds the exact builder, allocator and rebuild port for this result.
    pub const fn with_budget_in(builder: S, allocator: A, budget: P) -> Self {
        Self {
            allocator,
            builder,
            budget,
            marker: PhantomData,
        }
    }
}

impl<'de, K, A, S, B, P> DeserializeSeed<'de> for HashSetDeserializeSeed<K, A, S, B, P>
where
    A: Release,
    B: Backend<K>,
    P: BudgetPort<Rebuild>,
    S: BuildHasher,
    K: Eq + Hash + Deserialize<'de>,
{
    type Value = HashSet<K, A, S, B, P>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de, K, A, S, B, P> Visitor<'de> for HashSetDeserializeSeed<K, A, S, B, P>
where
    A: Release,
    B: Backend<K>,
    P: BudgetPort<Rebuild>,
    S: BuildHasher,
    K: Eq + Hash + Deserialize<'de>,
{
    type Value = HashSet<K, A, S, B, P>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("a sequence")
    }

    fn visit_seq<In: SeqAccess<'de>>(self, mut input: In) -> Result<Self::Value, In::Error> {
        let mut out = HashSet::with_budget_in(self.builder, self.allocator, self.budget);
        while let Some(value) = input.next_element()? {
            out.try_insert(value)
                .map_err(|e| In::Error::custom(e.error()))?;
        }
        Ok(out)
    }
}
