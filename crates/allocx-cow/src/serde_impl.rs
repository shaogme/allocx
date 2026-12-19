//! Transport the logical view; decoding never extends a deserializer's borrow.
use core::{fmt, marker::PhantomData};

use allocx_core::Release;
use allocx_string::String;
use allocx_vec::Vec;
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeSeed, Error, SeqAccess, Visitor},
};

use crate::Cow;

struct Excess;

/// Decodes UTF-8 as an owned string, regardless of whether the input was borrowed.
pub struct CowStrOwnedSeed<'a, A: ?Sized> {
    allocator: &'a A,
    max_bytes: usize,
}

impl<'a, A: Release + ?Sized> CowStrOwnedSeed<'a, A> {
    /// Selects the allocation domain of the owned representation.
    pub const fn new(allocator: &'a A) -> Self {
        Self {
            allocator,
            max_bytes: usize::MAX,
        }
    }

    /// Limits UTF-8 bytes copied by this seed; a format may use its own scratch.
    pub const fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }
}

impl<'de, 'a, A: Release + ?Sized> DeserializeSeed<'de> for CowStrOwnedSeed<'a, A> {
    type Value = Cow<'a, str, A>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_str(self)
    }
}

impl<'de, 'a, A: Release + ?Sized> Visitor<'de> for CowStrOwnedSeed<'a, A> {
    type Value = Cow<'a, str, A>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a UTF-8 string")
    }

    fn visit_str<E: Error>(self, text: &str) -> Result<Self::Value, E> {
        if text.len() > self.max_bytes {
            return Err(E::custom("Cow string byte limit exceeded"));
        }
        String::try_from_str_in(text, self.allocator)
            .map(Cow::owned)
            .map_err(E::custom)
    }
}

/// Decodes elements into a fresh owned slice, without preallocating from a size hint.
pub struct CowSliceOwnedSeed<'a, T, A: ?Sized> {
    allocator: &'a A,
    max_items: usize,
    item: PhantomData<fn() -> T>,
}

impl<'a, T, A: Release + ?Sized> CowSliceOwnedSeed<'a, T, A> {
    /// Selects the domain of the owned representation.
    pub const fn new(allocator: &'a A) -> Self {
        Self {
            allocator,
            max_items: usize::MAX,
            item: PhantomData,
        }
    }

    /// Limits actual input items. This does not bound decoding of an individual T.
    pub const fn with_max_items(mut self, max_items: usize) -> Self {
        self.max_items = max_items;
        self
    }
}

impl<'de, 'a, T: Clone + Deserialize<'de> + 'a, A: Release + ?Sized> DeserializeSeed<'de>
    for CowSliceOwnedSeed<'a, T, A>
{
    type Value = Cow<'a, [T], A>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de, 'a, T: Clone + Deserialize<'de> + 'a, A: Release + ?Sized> Visitor<'de>
    for CowSliceOwnedSeed<'a, T, A>
{
    type Value = Cow<'a, [T], A>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a sequence of slice elements")
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
        let mut owned = Vec::new_in(self.allocator);
        while owned.len() < self.max_items {
            let Some(value) = seq.next_element::<T>()? else {
                return Ok(Cow::owned(owned));
            };
            owned
                .try_push(value)
                .map_err(|e| S::Error::custom(e.error()))?;
        }
        seq.next_element_seed(Excess)?;
        Ok(Cow::owned(owned))
    }
}

impl<'de> DeserializeSeed<'de> for Excess {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, _: D) -> Result<(), D::Error> {
        Err(D::Error::custom("Cow slice input limit exceeded"))
    }
}
