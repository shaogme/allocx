//! An owned UTF-8 string backed by `allocx-vec` and an explicit allocator handle.
//! Byte-indexed edits validate UTF-8 character boundaries before changing the string.
//! The optional `serde` feature adds string serialization and allocator-aware deserialization.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

mod write_fmt;

pub use write_fmt::{WriteFmtCause, WriteFmtError};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicCause, PanicReport, Site, Unit};

use core::{
    borrow::{Borrow, BorrowMut},
    error::Error,
    fmt::{self, Arguments, Debug, Display, Formatter},
    hash::{Hash, Hasher},
    ops::{Deref, DerefMut},
    str::{self, Utf8Error, from_utf8_unchecked, from_utf8_unchecked_mut},
};

use allocx_core::{
    AllocRequest, AllocatorAware, BuildInError, CollectError, CollectParts, InsertErrorKind, NewIn,
    PushError, Release, ReserveError, TryClone, TryCloneIn, TryExtend, TryFromBorrowedIn,
    TryFromIterIn, TryPush, TryReserve, TryWithCapacityIn,
    typed::{GrantPolicy, Growth, ReservePolicy},
};
use allocx_vec::Vec;
use write_fmt::FmtSink;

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

#[cfg(feature = "panic-api")]
impl DescribePanic for StringEditError {
    fn panic_cause(&self) -> PanicCause {
        match *self {
            Self::Index(StringIndexError::OutOfBounds { index, len }) => {
                PanicCause::bounds(index, len, Unit::Bytes)
            }
            Self::Index(StringIndexError::NotCharBoundary { index }) => {
                PanicCause::not_char_boundary(index)
            }
            Self::Reserve(error) => PanicCause::reserve(error),
        }
    }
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

/// A failed iterator construction retaining the prefix, rejected item and tail.
pub type StringFromIterError<A, I> = CollectError<String<A>, Option<char>, I>;
/// Named resources recovered from a failed iterator construction.
pub type StringFromIterParts<A, I> = CollectParts<String<A>, Option<char>, I>;

/// Failed character append, including the rejected character.
pub type StringPushError = PushError<char>;

/// A seed that deserializes a string with an explicit allocator handle.
#[cfg(feature = "serde")]
pub struct StringDeserializeSeed<A: Release> {
    allocator: A,
}

#[cfg(feature = "serde")]
struct StringVisitor<A: Release> {
    allocator: A,
}

impl<A: Release> AllocatorAware for String<A> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<A: Release> TryCloneIn for String<A> {
    type Cloned<B: Release> = String<B>;

    fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Self::Cloned<B>, ReserveError> {
        self.clone_storage_in(allocator)
    }
}

impl<A: Release + Clone> TryClone for String<A> {
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        <Self as TryCloneIn>::try_clone_in(self, self.allocator().clone())
    }
}

impl<A: Release> NewIn for String<A> {
    fn new_in(allocator: A) -> Self {
        Self::new_in(allocator)
    }
}

impl<A: Release> TryWithCapacityIn for String<A> {
    fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_in(capacity, allocator)
    }
}

impl<A: Release> TryReserve for String<A> {
    fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve(additional)
    }
}

impl<A: Release> TryPush<char> for String<A> {
    fn try_push(&mut self, value: char) -> Result<(), PushError<char>> {
        self.try_push(value)
    }
}

impl<A: Release> TryFromIterIn for String<A> {
    type Item = char;
    type Error<I: Iterator<Item = Self::Item>> = StringFromIterError<A, I>;

    fn try_from_iter_in<I: IntoIterator<Item = Self::Item>>(
        input: I,
        allocator: A,
    ) -> Result<Self, Self::Error<I::IntoIter>> {
        let mut remaining = input.into_iter();
        let mut partial = Self::new_in(allocator);
        if let Err(error) = partial.try_reserve(remaining.size_hint().0) {
            return Err(CollectError::new(error, partial, None, remaining));
        }
        if let Err(error) = partial.try_extend(&mut remaining) {
            return Err(CollectError::new(
                error.error(),
                partial,
                Some(error.into_value()),
                remaining,
            ));
        }
        Ok(partial)
    }
}

impl<A: Release> TryExtend<char> for String<A> {
    fn try_extend<I: Iterator<Item = char>>(
        &mut self,
        input: &mut I,
    ) -> Result<(), PushError<char>> {
        self.try_extend(input)
    }
}

#[cfg(feature = "panic-api")]
impl<A: Release + Default> FromIterator<char> for String<A> {
    #[track_caller]
    fn from_iter<I: IntoIterator<Item = char>>(input: I) -> Self {
        PanicReport::or_raise(
            <Self as TryFromIterIn>::try_from_iter(input),
            const { Site::new("String::from_iter") },
        )
    }
}

#[cfg(feature = "panic-api")]
impl<A: Release> Extend<char> for String<A> {
    #[track_caller]
    fn extend<I: IntoIterator<Item = char>>(&mut self, input: I) {
        let mut tail = input.into_iter();
        let result = TryExtend::try_extend(self, &mut tail).map_err(|error| error.panic_cause());
        if let Err(cause) = result {
            drop(tail);
            PanicReport::raise(PanicReport::new(
                const { Site::new("String::extend") },
                cause,
            ));
        }
    }
}

impl<'a, A: Release + ?Sized> TryFromBorrowedIn<str, &'a A> for String<&'a A> {
    fn try_from_borrowed_in(value: &str, allocator: &'a A) -> Result<Self, BuildInError<&'a A>> {
        let mut owned = Self::try_with_capacity_in(value.len(), allocator)
            .map_err(|error| BuildInError::new(error, allocator))?;
        owned
            .try_push_str(value)
            .map_err(|error| BuildInError::new(error, allocator))?;
        Ok(owned)
    }
}

#[cfg(feature = "panic-api")]
impl<A: Release> String<A> {
    /// Like [`Self::try_with_capacity_in`], but panics if the requested capacity cannot be reserved.
    #[track_caller]
    pub fn with_capacity_in(capacity: usize, allocator: A) -> Self {
        PanicReport::or_raise(
            Self::try_with_capacity_in(capacity, allocator),
            const { Site::new("String::with_capacity_in") },
        )
    }

    /// Like [`Self::try_from_str_in`], but panics if the UTF-8 bytes cannot be copied.
    #[track_caller]
    pub fn from_str_in(text: &str, allocator: A) -> Self {
        PanicReport::or_raise(
            Self::try_from_str_in(text, allocator),
            const { Site::new("String::from_str_in") },
        )
    }

    /// Like [`Self::try_reserve`], but panics if growth fails.
    #[track_caller]
    pub fn reserve(&mut self, additional: usize) {
        PanicReport::or_raise(
            self.try_reserve(additional),
            const { Site::new("String::reserve") },
        );
    }

    /// Like [`Self::try_push`], but panics if growth fails.
    #[track_caller]
    pub fn push(&mut self, ch: char) {
        PanicReport::or_raise(self.try_push(ch), const { Site::new("String::push") });
    }

    /// Like [`Self::try_push_str`], but panics if growth fails.
    #[track_caller]
    pub fn push_str(&mut self, text: &str) {
        PanicReport::or_raise(
            self.try_push_str(text),
            const { Site::new("String::push_str") },
        );
    }

    /// Like [`Self::try_insert_str`], but panics if the byte index is not a character
    /// boundary within this string or if growth fails.
    #[track_caller]
    pub fn insert_str(&mut self, byte_index: usize, text: &str) {
        PanicReport::or_raise(
            self.try_insert_str(byte_index, text),
            const { Site::new("String::insert_str") },
        );
    }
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
        Self::try_with_capacity_with_policy_in(capacity, allocator, ReservePolicy::exact())
    }

    /// Creates empty storage with a policy for the initial request only.
    pub fn try_with_capacity_with_policy_in(
        capacity: usize,
        allocator: A,
        policy: ReservePolicy,
    ) -> Result<Self, ReserveError> {
        let bytes = Vec::try_with_capacity_with_policy_in(capacity, allocator, policy)?;
        Ok(Self { bytes })
    }

    /// Returns the number of UTF-8 bytes in the string.
    pub const fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Returns the number of authorized UTF-8 bytes that fit without growing.
    pub const fn usable_capacity(&self) -> usize {
        self.bytes.usable_capacity()
    }

    /// Original exact allocation request.
    pub const fn allocation_request(&self) -> Option<AllocRequest> {
        self.bytes.allocation_request()
    }

    /// Requested bytes, or zero without an allocation.
    pub const fn requested_bytes(&self) -> usize {
        self.bytes.requested_bytes()
    }

    /// Authorized bytes, including any non-element tail.
    pub const fn granted_bytes(&self) -> usize {
        self.bytes.granted_bytes()
    }

    /// Capacity represented by the exact request.
    pub const fn requested_capacity(&self) -> usize {
        self.bytes.requested_capacity()
    }

    /// Capacity not yet occupied by values.
    pub const fn spare_capacity(&self) -> usize {
        self.usable_capacity() - self.len()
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
        <Self as TryCloneIn>::try_clone_in(self, allocator)
    }

    fn clone_storage_in<B: Release>(&self, allocator: B) -> Result<String<B>, ReserveError> {
        Ok(String {
            bytes: self
                .bytes
                .try_clone_with_policy_in(allocator, ReservePolicy::exact())?,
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
        <Self as TryClone>::try_clone(self)
    }

    /// Builds a string from characters, retaining its prefix and remainder on failure.
    pub fn try_from_iter_in<I>(
        input: I,
        allocator: A,
    ) -> Result<Self, StringFromIterError<A, I::IntoIter>>
    where
        I: IntoIterator<Item = char>,
    {
        <Self as TryFromIterIn>::try_from_iter_in(input, allocator)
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
        self.try_reserve_with(additional, ReservePolicy::grow_exact())
    }

    /// Reserves additional bytes with the supplied one-call policy.
    pub fn try_reserve_with(
        &mut self,
        additional: usize,
        policy: ReservePolicy,
    ) -> Result<(), ReserveError> {
        self.bytes.try_reserve_with(additional, policy)
    }

    /// Appends a UTF-8 string, reserving all required bytes before changing the contents.
    pub fn try_push_str(&mut self, text: &str) -> Result<(), ReserveError> {
        // Construct GROW_EXACT here: an address-promoted policy constant can force a
        // generic call per fragment instead of specializing this default short-write path.
        self.try_push_str_with(
            text,
            ReservePolicy::new(Growth::Doubling, GrantPolicy::Exact),
        )
    }

    /// Appends the complete fragment or nothing, using `policy` only if new storage is needed.
    pub fn try_push_str_with(
        &mut self,
        text: &str,
        policy: ReservePolicy,
    ) -> Result<(), ReserveError> {
        self.bytes
            .try_extend_from_slice_with(text.as_bytes(), policy)
    }

    /// Appends formatted text in a single pass, committing complete UTF-8 fragments.
    ///
    /// A storage error stops all subsequent writes, even if a formatter ignores the
    /// error. The first such error takes precedence over a formatter's return value.
    /// Fragment boundaries are chosen by the formatter and are not stable offsets
    /// in the format string. Callbacks are never replayed.
    ///
    /// On failure the caller may keep the prefix or use [`Self::truncate`] with
    /// [`WriteFmtError::original_len`] to undo the append without shrinking capacity.
    /// If a formatter panics the panic propagates; committed fragments remain valid.
    pub fn try_write_fmt(&mut self, args: fmt::Arguments<'_>) -> Result<(), WriteFmtError> {
        self.try_write_fmt_with(args, ReservePolicy::grow_exact())
    }

    /// As [Self::try_write_fmt], with a policy for every issuance in this one formatting call.
    pub fn try_write_fmt_with(
        &mut self,
        args: fmt::Arguments<'_>,
        policy: ReservePolicy,
    ) -> Result<(), WriteFmtError> {
        FmtSink::append(self, args, policy)
    }

    /// Appends one Unicode scalar value, returning it on failure.
    pub fn try_push(&mut self, ch: char) -> Result<(), StringPushError> {
        self.try_push_with(ch, ReservePolicy::grow_exact())
    }

    /// As [Self::try_push], choosing the policy for the entire scalar's encoding.
    pub fn try_push_with(
        &mut self,
        ch: char,
        policy: ReservePolicy,
    ) -> Result<(), StringPushError> {
        let mut encoded = [0; 4];
        self.try_push_str_with(ch.encode_utf8(&mut encoded), policy)
            .map_err(|error| PushError::new(error, ch))
    }

    /// Appends characters, preserving the committed prefix and returning the failed character.
    pub fn try_extend<I: Iterator<Item = char>>(
        &mut self,
        input: &mut I,
    ) -> Result<(), StringPushError> {
        self.try_extend_with(input, ReservePolicy::grow_exact())
    }

    /// Commits one scalar at a time with this policy. On refusal `input` is past the returned
    /// scalar; no size hint, callback replay or whole-iterator rollback is required.
    pub fn try_extend_with<I: Iterator<Item = char>>(
        &mut self,
        input: &mut I,
        policy: ReservePolicy,
    ) -> Result<(), StringPushError> {
        for character in input {
            self.try_push_with(character, policy)?;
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
        self.try_insert_str_with(byte_index, text, ReservePolicy::grow_exact())
    }

    /// Validates the byte index before reserving for the whole insertion, even for empty text.
    pub fn try_insert_str_with(
        &mut self,
        byte_index: usize,
        text: &str,
        policy: ReservePolicy,
    ) -> Result<(), StringEditError> {
        self.check_boundary(byte_index, true)
            .map_err(StringEditError::Index)?;
        self.bytes
            .try_insert_from_slice_with(byte_index, text.as_bytes(), policy)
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

impl<A: Release, B: Release> PartialEq<String<B>> for String<A> {
    fn eq(&self, other: &String<B>) -> bool {
        self.as_str() == other.as_str()
    }
}

impl<A: Release> Eq for String<A> {}

impl<A: Release> Hash for String<A> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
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

/// A fresh formatting operation stopped. The partial text still owns its allocator.
pub struct FormatBuildError<A: Release> {
    partial: String<A>,
    error: WriteFmtError,
}

impl<A: Release> FormatBuildError<A> {
    /// Describes the first failure and the exact number of committed UTF-8 bytes.
    pub const fn error(&self) -> WriteFmtError {
        self.error
    }

    /// Borrows every complete fragment written before the failure.
    pub const fn partial(&self) -> &String<A> {
        &self.partial
    }

    /// Recovers both the partially built string and its original diagnostic.
    pub fn into_parts(self) -> (String<A>, WriteFmtError) {
        (self.partial, self.error)
    }
}

impl<A: Release> Display for FormatBuildError<A> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.error, f)
    }
}

impl<A: Release> Debug for FormatBuildError<A> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("FormatBuildError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl<A: Release> Error for FormatBuildError<A> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.error)
    }
}

/// Writes the supplied arguments once, directly into a new string in this domain.
pub fn try_format_in<A: Release>(
    allocator: A,
    args: Arguments<'_>,
) -> Result<String<A>, FormatBuildError<A>> {
    let mut partial = String::new_in(allocator);
    match partial.try_write_fmt(args) {
        Ok(()) => Ok(partial),
        Err(error) => Err(FormatBuildError { partial, error }),
    }
}

/// Formats directly into a new allocator-aware string. Accepts
/// `try_format!(in allocator; "…", args…)`, or a default allocator selected
/// by the result type. Errors retain the partial output; callbacks are not replayed.
#[macro_export]
macro_rules! try_format {
    (in $allocator:expr; $($args:tt)+) => {
        $crate::try_format_in($allocator, $crate::__format::format_args!($($args)+))
    };
    ($($args:tt)+) => {
        $crate::try_format!(in $crate::__format::Default::default(); $($args)+)
    };
}

#[cfg(feature = "panic-api")]
impl<A: Release> DescribePanic for FormatBuildError<A> {
    fn panic_cause(&self) -> PanicCause {
        let error = self.error();
        let reserve = match error.cause() {
            WriteFmtCause::Format => None,
            WriteFmtCause::Reserve(cause) => Some(cause),
        };
        PanicCause::format(error.original_len(), error.appended_bytes(), reserve)
    }
}

/// Completes a formatted string, dropping its partial output before raising.
#[doc(hidden)]
#[cfg(feature = "panic-api")]
#[track_caller]
pub fn finish_format<A: Release>(result: Result<String<A>, FormatBuildError<A>>) -> String<A> {
    PanicReport::or_raise(result, const { Site::new("format!") })
}

/// Panic-on-error counterpart of [`try_format!`]; it never replays a formatter.
#[cfg(feature = "panic-api")]
#[macro_export]
macro_rules! format {
    (in $allocator:expr; $($args:tt)+) => {
        // Keep an explicitly borrowed temporary domain alive for the call expression,
        // but end formatter argument temporaries before the library raises its panic.
        match $allocator {
            domain => {
                let result = $crate::try_format!(in domain; $($args)+);
                $crate::finish_format(result)
            }
        }
    };
    ($($args:tt)+) => {
        $crate::format!(in $crate::__format::Default::default(); $($args)+)
    };
}

#[doc(hidden)]
pub mod __format {
    pub use core::{default::Default, format_args};
}
