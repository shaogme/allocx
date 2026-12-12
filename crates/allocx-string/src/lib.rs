//! An owned UTF-8 string backed by `allocx-vec` and an explicit allocator handle.
//! Byte-indexed edits validate UTF-8 character boundaries before changing the string.
//! The optional `serde` feature adds string serialization and allocator-aware deserialization.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{
    borrow::{Borrow, BorrowMut},
    fmt::{self, Display, Formatter},
    ops::{Deref, DerefMut},
    str::{self, Utf8Error, from_utf8_unchecked, from_utf8_unchecked_mut},
};

use allocx_core::{Release, ReserveError};
use allocx_vec::{InsertErrorKind, Vec};

#[cfg(feature = "serde")]
use serde::{
    Deserializer, Serialize, Serializer,
    de::{DeserializeSeed, Error as DeError, Visitor},
};

/// A byte index that is outside the string or is not a UTF-8 character boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StringIndexError {
    /// The index exceeds the string length, or names the end for an operation requiring a char.
    OutOfBounds {
        /// The byte index supplied by the caller.
        index: usize,
        /// The string length in bytes when the request was checked.
        len: usize,
    },
    /// The index is in range but lies inside a UTF-8 code point.
    NotCharBoundary {
        /// The byte index that is not a UTF-8 character boundary.
        index: usize,
    },
}

/// Why a string edit could not be committed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StringEditError {
    /// The byte index was invalid.
    Index(StringIndexError),
    /// The byte buffer could not grow.
    Reserve(ReserveError),
}

/// An invalid UTF-8 conversion that retains the original bytes and validation error.
pub struct StringFromUtf8Error<A: Release> {
    bytes: Vec<u8, A>,
    error: Utf8Error,
}

impl<A: Release> StringFromUtf8Error<A> {
    /// Returns the UTF-8 validation error.
    pub const fn utf8_error(&self) -> Utf8Error {
        self.error
    }

    /// Returns the first byte position that was not valid UTF-8.
    pub const fn valid_up_to(&self) -> usize {
        self.error.valid_up_to()
    }

    /// Returns the length of the invalid sequence when it is known.
    pub const fn error_len(&self) -> Option<usize> {
        self.error.error_len()
    }

    /// Returns the original bytes without copying them.
    pub fn into_bytes(self) -> Vec<u8, A> {
        self.bytes
    }
}

/// An owned UTF-8 string backed by `allocx_vec::Vec`.
pub struct String<A: Release> {
    bytes: Vec<u8, A>,
}

/// Named values recovered from a failed character iterator construction.
pub struct StringFromIterParts<A: Release, I> {
    /// The capacity or allocation error.
    pub error: ReserveError,
    /// The valid UTF-8 prefix and its allocator handle.
    pub partial: String<A>,
    /// The character that could not be appended, if any.
    pub failed_character: Option<char>,
    /// The unconsumed input iterator.
    pub remaining: I,
}

/// A failed string append that returns the character it could not store.
pub struct StringPushError {
    error: ReserveError,
    character: char,
}

impl StringPushError {
    /// Returns the byte capacity or allocation error.
    pub const fn error(&self) -> ReserveError {
        self.error
    }

    /// Returns the character that was not appended.
    pub const fn into_character(self) -> char {
        self.character
    }
}

/// A character iterator construction failure that retains its prefix and remainder.
pub struct StringFromIterError<A: Release, I> {
    error: ReserveError,
    partial: String<A>,
    failed_character: Option<char>,
    remaining: I,
}

impl<A: Release, I> StringFromIterError<A, I> {
    /// Returns the capacity or allocation error.
    pub const fn error(&self) -> ReserveError {
        self.error
    }

    /// Returns the valid UTF-8 prefix and its allocator handle.
    pub const fn partial(&self) -> &String<A> {
        &self.partial
    }

    /// Returns the character that could not be appended, if any.
    pub const fn failed_character(&self) -> Option<char> {
        self.failed_character
    }

    /// Returns the unconsumed iterator.
    pub const fn remaining(&self) -> &I {
        &self.remaining
    }

    /// Recovers all named parts of the failed construction.
    pub fn into_parts(self) -> StringFromIterParts<A, I> {
        StringFromIterParts {
            error: self.error,
            partial: self.partial,
            failed_character: self.failed_character,
            remaining: self.remaining,
        }
    }
}

/// A seed that deserializes a string with an explicit allocator handle.
#[cfg(feature = "serde")]
pub struct StringDeserializeSeed<A: Release> {
    allocator: A,
}

#[cfg(feature = "serde")]
struct StringVisitor<A: Release> {
    allocator: A,
}

impl<A: Release> String<A> {
    /// Creates an empty string without requesting storage.
    pub fn new_in(allocator: A) -> Self {
        Self {
            bytes: Vec::new_in(allocator),
        }
    }

    /// Creates an empty string with at least the requested byte capacity.
    pub fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        let bytes = Vec::try_with_capacity_in(capacity, allocator)?;
        Ok(Self { bytes })
    }

    /// Returns the number of UTF-8 bytes in the string.
    pub const fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Returns the byte capacity.
    pub const fn capacity(&self) -> usize {
        self.bytes.capacity()
    }

    /// Reports whether the string contains no bytes.
    pub const fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Returns the allocator handle held by the byte vector.
    pub const fn allocator(&self) -> &A {
        self.bytes.allocator()
    }

    /// Returns the contents as a UTF-8 string slice.
    pub fn as_str(&self) -> &str {
        // SAFETY: Construction validates incoming bytes and every mutator writes only complete
        // UTF-8 strings or removes/truncates at validated character boundaries.
        unsafe { from_utf8_unchecked(self.bytes.as_slice()) }
    }

    /// Returns the contents as an exclusive UTF-8 string slice.
    pub fn as_mut_str(&mut self) -> &mut str {
        // SAFETY: The string invariant guarantees the bytes are valid UTF-8, and `&mut self`
        // provides exclusive access for the lifetime of the returned string slice.
        unsafe { from_utf8_unchecked_mut(self.bytes.as_mut_slice()) }
    }

    /// Clones the contents into an explicitly supplied allocator domain.
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<String<B>, ReserveError> {
        Ok(String {
            bytes: self.bytes.try_clone_in(allocator)?,
        })
    }

    /// Copies a string slice into the supplied allocator domain.
    pub fn try_from_str_in(text: &str, allocator: A) -> Result<Self, ReserveError> {
        let mut value = Self::new_in(allocator);
        value.try_push_str(text)?;
        Ok(value)
    }

    /// Clones this string into a cloned allocator handle's domain.
    pub fn try_clone(&self) -> Result<Self, ReserveError>
    where
        A: Clone,
    {
        self.try_clone_in(self.allocator().clone())
    }

    /// Builds a string from characters, retaining its prefix and remainder on failure.
    pub fn try_from_iter_in<I>(
        input: I,
        allocator: A,
    ) -> Result<Self, StringFromIterError<A, I::IntoIter>>
    where
        I: IntoIterator<Item = char>,
    {
        let mut remaining = input.into_iter();
        let mut value = Self::new_in(allocator);
        if let Err(error) = value.try_reserve(remaining.size_hint().0) {
            return Err(StringFromIterError {
                error,
                partial: value,
                failed_character: None,
                remaining,
            });
        }
        while let Some(character) = remaining.next() {
            if let Err(error) = value.try_push(character) {
                return Err(StringFromIterError {
                    error,
                    partial: value,
                    failed_character: Some(character),
                    remaining,
                });
            }
        }
        Ok(value)
    }

    /// Converts a byte vector into a string without copying when its bytes are valid UTF-8.
    pub fn try_from_utf8(bytes: Vec<u8, A>) -> Result<Self, StringFromUtf8Error<A>> {
        match str::from_utf8(bytes.as_slice()) {
            Ok(_) => Ok(Self { bytes }),
            Err(error) => Err(StringFromUtf8Error { bytes, error }),
        }
    }

    /// Reserves enough byte capacity for `additional` bytes.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.bytes.try_reserve(additional)
    }

    /// Appends a UTF-8 string, reserving all required bytes before changing the contents.
    pub fn try_push_str(&mut self, text: &str) -> Result<(), ReserveError> {
        self.bytes.try_extend_from_slice(text.as_bytes())
    }

    /// Appends one Unicode scalar value.
    pub fn try_push(&mut self, ch: char) -> Result<(), ReserveError> {
        let mut encoded = [0; 4];
        self.try_push_str(ch.encode_utf8(&mut encoded))
    }

    /// Appends characters, preserving the committed prefix and returning the failed character.
    pub fn try_extend<I: Iterator<Item = char>>(
        &mut self,
        input: &mut I,
    ) -> Result<(), StringPushError> {
        for character in input.by_ref() {
            if let Err(error) = self.try_push(character) {
                return Err(StringPushError { error, character });
            }
        }
        Ok(())
    }

    /// Removes and returns the final Unicode scalar value.
    pub fn pop(&mut self) -> Option<char> {
        let ch = self.as_str().chars().next_back()?;
        let new_len = self.len() - ch.len_utf8();
        self.bytes.truncate(new_len);
        Some(ch)
    }

    /// Removes the character beginning at `byte_index`.
    pub fn remove(&mut self, byte_index: usize) -> Result<char, StringIndexError> {
        let len = self.len();
        if byte_index >= len {
            return Err(StringIndexError::OutOfBounds {
                index: byte_index,
                len,
            });
        }
        if !self.as_str().is_char_boundary(byte_index) {
            return Err(StringIndexError::NotCharBoundary { index: byte_index });
        }
        let Some(ch) = self
            .as_str()
            .get(byte_index..)
            .and_then(|suffix| suffix.chars().next())
        else {
            return Err(StringIndexError::OutOfBounds {
                index: byte_index,
                len,
            });
        };
        let removed_len = ch.len_utf8();
        let suffix_start = byte_index + removed_len;
        self.bytes
            .as_mut_slice()
            .copy_within(suffix_start..len, byte_index);
        self.bytes.truncate(len - removed_len);
        Ok(ch)
    }

    /// Inserts a UTF-8 string at a valid byte boundary.
    pub fn try_insert_str(&mut self, byte_index: usize, text: &str) -> Result<(), StringEditError> {
        self.check_boundary(byte_index, true)
            .map_err(StringEditError::Index)?;
        self.bytes
            .try_insert_from_slice(byte_index, text.as_bytes())
            .map_err(|error| match error {
                InsertErrorKind::OutOfBounds { index, len } => {
                    StringEditError::Index(StringIndexError::OutOfBounds { index, len })
                }
                InsertErrorKind::Reserve(error) => StringEditError::Reserve(error),
                _ => StringEditError::Reserve(ReserveError::CapacityOverflow),
            })
    }

    /// Truncates the string at a valid UTF-8 byte boundary.
    pub fn truncate(&mut self, byte_index: usize) -> Result<(), StringIndexError> {
        self.check_boundary(byte_index, true)?;
        self.bytes.truncate(byte_index);
        Ok(())
    }

    /// Removes all contents while retaining the byte allocation.
    pub fn clear(&mut self) {
        self.bytes.clear();
    }

    fn check_boundary(&self, byte_index: usize, allow_end: bool) -> Result<(), StringIndexError> {
        if byte_index > self.len() || (!allow_end && byte_index == self.len()) {
            return Err(StringIndexError::OutOfBounds {
                index: byte_index,
                len: self.len(),
            });
        }
        if !self.as_str().is_char_boundary(byte_index) {
            return Err(StringIndexError::NotCharBoundary { index: byte_index });
        }
        Ok(())
    }
}

impl<A: Release> AsRef<str> for String<A> {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl<A: Release> Borrow<str> for String<A> {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl<A: Release> BorrowMut<str> for String<A> {
    fn borrow_mut(&mut self) -> &mut str {
        self.as_mut_str()
    }
}

impl<A: Release> Deref for String<A> {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        self.as_str()
    }
}

impl<A: Release> DerefMut for String<A> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_mut_str()
    }
}

#[cfg(feature = "serde")]
impl<A: Release> StringDeserializeSeed<A> {
    /// Creates a string seed that owns the supplied allocator handle.
    pub const fn new(allocator: A) -> Self {
        Self { allocator }
    }
}

#[cfg(feature = "serde")]
impl<'de, A: Release> DeserializeSeed<'de> for StringDeserializeSeed<A> {
    type Value = String<A>;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_str(StringVisitor {
            allocator: self.allocator,
        })
    }
}

#[cfg(feature = "serde")]
impl<'de, A: Release> Visitor<'de> for StringVisitor<A> {
    type Value = String<A>;

    fn expecting(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("a string")
    }

    fn visit_str<E>(self, text: &str) -> Result<Self::Value, E>
    where
        E: DeError,
    {
        String::try_from_str_in(text, self.allocator).map_err(<E as DeError>::custom)
    }
}

#[cfg(feature = "serde")]
impl<A: Release> Serialize for String<A> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<A: Release> Display for String<A> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(self.as_str(), formatter)
    }
}
