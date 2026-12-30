//! Fixed-buffer counterpart to the fixture's schema reader. It is not a general wire format.
use core::fmt;

use serde::{
    Serialize, Serializer,
    ser::{self, Impossible, SerializeSeq, SerializeTuple},
};

#[derive(Debug)]
pub(super) enum Error {
    UnsupportedShape,
    OutputFull,
    ItemCount,
    Custom,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnsupportedShape => "unsupported schema writer shape",
            Self::OutputFull => "schema output buffer is full",
            Self::ItemCount => "schema item count is invalid",
            Self::Custom => "value failed to serialize",
        })
    }
}

impl core::error::Error for Error {}

impl ser::Error for Error {
    fn custom<T: fmt::Display>(_: T) -> Self {
        Self::Custom
    }
}

pub(super) struct Writer<'a> {
    bytes: &'a mut [u8],
    used: usize,
}

impl<'a> Writer<'a> {
    #[inline(never)]
    pub(super) fn encode<T: Serialize + ?Sized>(
        value: &T,
        bytes: &'a mut [u8],
    ) -> Result<&'a [u8], Error> {
        let mut writer = Self { bytes, used: 0 };
        value.serialize(&mut writer)?;
        let Self { bytes, used } = writer;
        Ok(&bytes[..used])
    }

    fn put(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let dst = self
            .bytes
            .get_mut(self.used..)
            .and_then(|tail| tail.get_mut(..bytes.len()))
            .ok_or(Error::OutputFull)?;
        dst.copy_from_slice(bytes);
        self.used += bytes.len();
        Ok(())
    }
}

pub(super) struct Items<'a, 'buf> {
    writer: &'a mut Writer<'buf>,
    remaining: usize,
}

impl Items<'_, '_> {
    fn element<T: Serialize + ?Sized>(&mut self, item: &T) -> Result<(), Error> {
        if self.remaining == 0 {
            return Err(Error::ItemCount);
        }
        item.serialize(&mut *self.writer)?;
        self.remaining -= 1;
        Ok(())
    }

    fn finish(self) -> Result<(), Error> {
        if self.remaining == 0 {
            Ok(())
        } else {
            Err(Error::ItemCount)
        }
    }
}

impl SerializeSeq for Items<'_, '_> {
    type Ok = ();
    type Error = Error;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, item: &T) -> Result<(), Error> {
        self.element(item)
    }

    fn end(self) -> Result<(), Error> {
        self.finish()
    }
}

impl SerializeTuple for Items<'_, '_> {
    type Ok = ();
    type Error = Error;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, item: &T) -> Result<(), Error> {
        self.element(item)
    }

    fn end(self) -> Result<(), Error> {
        self.finish()
    }
}

macro_rules! unsupported {
    ($($method:ident($($arg:ty),*) -> $result:ty;)*) => {
        $(
            fn $method(self, $(_: $arg),*) -> Result<$result, Error> {
                Err(Error::UnsupportedShape)
            }
        )*
    };
}

impl<'a, 'buf> Serializer for &'a mut Writer<'buf> {
    type Ok = ();
    type Error = Error;
    type SerializeSeq = Items<'a, 'buf>;
    type SerializeTuple = Items<'a, 'buf>;
    type SerializeTupleStruct = Impossible<(), Error>;
    type SerializeTupleVariant = Impossible<(), Error>;
    type SerializeMap = Impossible<(), Error>;
    type SerializeStruct = Impossible<(), Error>;
    type SerializeStructVariant = Impossible<(), Error>;

    fn serialize_u8(self, value: u8) -> Result<(), Error> {
        self.put(&[value])
    }

    fn serialize_u32(self, value: u32) -> Result<(), Error> {
        self.put(&value.to_le_bytes())
    }

    fn serialize_u64(self, value: u64) -> Result<(), Error> {
        self.put(&value.to_le_bytes())
    }

    fn serialize_bool(self, value: bool) -> Result<(), Error> {
        self.serialize_u8(u8::from(value))
    }

    fn serialize_str(self, value: &str) -> Result<(), Error> {
        self.serialize_bytes(value.as_bytes())
    }

    fn serialize_bytes(self, value: &[u8]) -> Result<(), Error> {
        let len = u8::try_from(value.len()).map_err(|_| Error::ItemCount)?;
        self.serialize_u8(len)?;
        self.put(value)
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, Error> {
        let len = len.ok_or(Error::ItemCount)?;
        self.serialize_u8(u8::try_from(len).map_err(|_| Error::ItemCount)?)?;
        self.serialize_tuple(len)
    }

    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, Error> {
        Ok(Items {
            writer: self,
            remaining: len,
        })
    }

    fn is_human_readable(&self) -> bool {
        false
    }

    unsupported! {
        serialize_i8(i8) -> ();
        serialize_i16(i16) -> ();
        serialize_i32(i32) -> ();
        serialize_i64(i64) -> ();
        serialize_i128(i128) -> ();
        serialize_u16(u16) -> ();
        serialize_u128(u128) -> ();
        serialize_f32(f32) -> ();
        serialize_f64(f64) -> ();
        serialize_char(char) -> ();
        serialize_none() -> ();
        serialize_unit() -> ();
        serialize_unit_struct(&'static str) -> ();
        serialize_unit_variant(&'static str, u32, &'static str) -> ();
        serialize_tuple_struct(&'static str, usize) -> Self::SerializeTupleStruct;
        serialize_tuple_variant(&'static str, u32, &'static str, usize) -> Self::SerializeTupleVariant;
        serialize_map(Option<usize>) -> Self::SerializeMap;
        serialize_struct(&'static str, usize) -> Self::SerializeStruct;
        serialize_struct_variant(&'static str, u32, &'static str, usize) -> Self::SerializeStructVariant;
    }

    fn collect_str<T: fmt::Display + ?Sized>(self, _: &T) -> Result<(), Error> {
        Err(Error::UnsupportedShape)
    }

    fn serialize_some<T: Serialize + ?Sized>(self, _: &T) -> Result<(), Error> {
        Err(Error::UnsupportedShape)
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: &T,
    ) -> Result<(), Error> {
        Err(Error::UnsupportedShape)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<(), Error> {
        Err(Error::UnsupportedShape)
    }
}
