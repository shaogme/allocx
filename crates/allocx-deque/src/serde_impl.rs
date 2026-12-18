//! Only logical contents cross the wire. Seeds do not trust size hints or
//! invent allocator identities.
use core::{
    fmt::{self, Formatter},
    marker::PhantomData,
};

use allocx_core::Release;
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeSeed, Error, SeqAccess, Visitor},
};

use crate::{LinkedList, VecDeque};

/// Decodes the logical elements into a VecDeque in the caller's domain.
pub struct VecDequeDeserializeSeed<T, A> {
    allocator: A,
    marker: PhantomData<fn() -> T>,
}

impl<T, A> VecDequeDeserializeSeed<T, A> {
    /// Uses this allocator for all storage owned by the result.
    pub const fn new(allocator: A) -> Self {
        Self {
            allocator,
            marker: PhantomData,
        }
    }
}

impl<'de, T, A> DeserializeSeed<'de> for VecDequeDeserializeSeed<T, A>
where
    A: Release,
    T: Deserialize<'de>,
{
    type Value = VecDeque<T, A>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de, T, A> Visitor<'de> for VecDequeDeserializeSeed<T, A>
where
    A: Release,
    T: Deserialize<'de>,
{
    type Value = VecDeque<T, A>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("a sequence")
    }

    fn visit_seq<In: SeqAccess<'de>>(self, mut input: In) -> Result<Self::Value, In::Error> {
        let mut out = VecDeque::new_in(self.allocator);
        while let Some(value) = input.next_element()? {
            out.try_push_back(value)
                .map_err(|e| In::Error::custom(e.error()))?;
        }
        Ok(out)
    }
}

/// Decodes the logical elements into a LinkedList in the caller's domain.
pub struct LinkedListDeserializeSeed<T, A> {
    allocator: A,
    marker: PhantomData<fn() -> T>,
}

impl<T, A> LinkedListDeserializeSeed<T, A> {
    /// Uses this allocator for all storage owned by the result.
    pub const fn new(allocator: A) -> Self {
        Self {
            allocator,
            marker: PhantomData,
        }
    }
}

impl<'de, T, A> DeserializeSeed<'de> for LinkedListDeserializeSeed<T, A>
where
    A: Release,
    T: Deserialize<'de>,
{
    type Value = LinkedList<T, A>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de, T, A> Visitor<'de> for LinkedListDeserializeSeed<T, A>
where
    A: Release,
    T: Deserialize<'de>,
{
    type Value = LinkedList<T, A>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("a sequence")
    }

    fn visit_seq<In: SeqAccess<'de>>(self, mut input: In) -> Result<Self::Value, In::Error> {
        let mut out = LinkedList::new_in(self.allocator);
        while let Some(value) = input.next_element()? {
            out.try_push_back(value)
                .map_err(|e| In::Error::custom(e.error()))?;
        }
        Ok(out)
    }
}
