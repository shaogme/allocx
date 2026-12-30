//! Test-only schema decoder: fixed-width LE scalars, one-byte lengths, no type tags.
use core::str::from_utf8;

use serde::{
    Deserializer,
    de::{DeserializeSeed, Error as DeError, SeqAccess, Visitor, value::Error},
    forward_to_deserialize_any,
};

pub(super) struct Reader<'a>(&'a [u8]);

struct Items<'r, 'de> {
    reader: &'r mut Reader<'de>,
    left: usize,
}

impl<'a> Reader<'a> {
    pub(super) fn decode<S: DeserializeSeed<'a>>(
        seed: S,
        bytes: &'a [u8],
    ) -> Result<S::Value, Error> {
        let mut reader = Reader(bytes);
        let value = seed.deserialize(&mut reader)?;
        if !reader.0.is_empty() {
            return Err(Error::custom("trailing bytes"));
        }
        Ok(value)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let (val, tail) = self
            .0
            .split_at_checked(n)
            .ok_or_else(|| Error::custom("truncated"))?;
        self.0 = tail;
        Ok(val)
    }

    fn items<'de, V: Visitor<'de>>(&mut self, n: usize, v: V) -> Result<V::Value, Error>
    where
        'a: 'de,
    {
        let mut items = Items {
            reader: self,
            left: n,
        };
        let value = v.visit_seq(&mut items)?;
        if items.left != 0 {
            return Err(Error::custom("unconsumed sequence"));
        }
        Ok(value)
    }
}

impl<'a: 'de, 'de> SeqAccess<'de> for Items<'_, 'a> {
    type Error = Error;

    fn next_element_seed<S: DeserializeSeed<'de>>(
        &mut self,
        s: S,
    ) -> Result<Option<S::Value>, Error> {
        if self.left == 0 {
            return Ok(None);
        }
        self.left -= 1;
        s.deserialize(&mut *self.reader).map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(usize::MAX)
    }
}

impl<'a: 'de, 'de> Deserializer<'de> for &mut Reader<'a> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Error> {
        Err(Error::custom("no type tags"))
    }

    fn deserialize_u8<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        v.visit_u8(self.take(1)?[0])
    }

    fn deserialize_u32<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        v.visit_u32(u32::from_le_bytes(
            self.take(4)?.try_into().map_err(Error::custom)?,
        ))
    }

    fn deserialize_u64<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        v.visit_u64(u64::from_le_bytes(
            self.take(8)?.try_into().map_err(Error::custom)?,
        ))
    }

    fn deserialize_bool<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        match self.take(1)?[0] {
            0 => v.visit_bool(false),
            1 => v.visit_bool(true),
            _ => Err(Error::custom("bad bool")),
        }
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        let count = self.take(1)?[0];
        v.visit_borrowed_bytes(self.take(count.into())?)
    }

    fn deserialize_str<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        let count = self.take(1)?[0];
        v.visit_borrowed_str(from_utf8(self.take(count.into())?).map_err(Error::custom)?)
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, n: usize, v: V) -> Result<V::Value, Error> {
        self.items(n, v)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        let n = self.take(1)?[0];
        self.items(n.into(), v)
    }
    forward_to_deserialize_any! {i8 i16 i32 i64 i128 u16 u128 f32 f64 char string byte_buf option unit unit_struct newtype_struct tuple_struct map struct enum identifier ignored_any}
}
