//! A fallible contiguous vector backed by an explicitly supplied allocator.
//! The crate is `no_std` and does not select a global or default allocator.
//! `Vec` dereferences to its initialized slice; iterator construction and cloning stay fallible.
//! The optional `serde` feature adds sequence serialization and allocator-aware deserialization.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{
    borrow::{Borrow, BorrowMut},
    iter::FusedIterator,
    mem::{ManuallyDrop, forget, size_of},
    ops::{Deref, DerefMut},
    ptr::{NonNull, copy, copy_nonoverlapping, read},
    slice,
};

use allocx_core::{InitGuard, RawBuffer, Release, ReserveError};

#[cfg(feature = "serde")]
use core::{
    fmt::{self, Formatter},
    marker::PhantomData,
};

#[cfg(feature = "serde")]
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{DeserializeSeed, Error as DeError, SeqAccess, Visitor},
    ser::SerializeSeq,
};

/// Why an insertion failed before committing the input value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum InsertErrorKind {
    /// The requested index was outside `0..=len`.
    OutOfBounds {
        /// The index supplied by the caller.
        index: usize,
        /// The vector length when the request was checked.
        len: usize,
    },
    /// Capacity growth failed.
    Reserve(ReserveError),
}

/// A failed push that returns ownership of the input element.
#[derive(Debug)]
pub struct PushError<T> {
    error: ReserveError,
    value: T,
}

impl<T> PushError<T> {
    /// Returns the fixed-size capacity error.
    pub const fn error(&self) -> ReserveError {
        self.error
    }

    /// Returns the element that was not inserted.
    pub fn into_value(self) -> T {
        self.value
    }
}

/// A failed insertion that returns ownership of the input element.
#[derive(Debug)]
pub struct InsertError<T> {
    error: InsertErrorKind,
    value: T,
}

impl<T> InsertError<T> {
    /// Returns the index or capacity error.
    pub const fn error(&self) -> InsertErrorKind {
        self.error
    }

    /// Returns the element that was not inserted.
    pub fn into_value(self) -> T {
        self.value
    }
}

/// An owning, double-ended iterator that releases its backing block on drop.
pub struct IntoIter<T, A: Release> {
    buffer: RawBuffer<T, A>,
    front: usize,
    back: usize,
}

/// A fallible contiguous collection that owns its allocator handle.
pub struct Vec<T, A: Release> {
    buffer: RawBuffer<T, A>,
    len: usize,
}

/// Named values recovered from a failed iterator construction.
pub struct TryFromIterParts<T, A: Release, I> {
    /// The capacity or allocation error.
    pub error: ReserveError,
    /// The elements accepted before the failure, with their allocator handle.
    pub partial: Vec<T, A>,
    /// The item that could not be inserted, if iteration had started.
    pub failed_value: Option<T>,
    /// The unconsumed input iterator.
    pub remaining: I,
}

/// An iterator construction failure that retains every uncommitted resource.
pub struct TryFromIterError<T, A: Release, I> {
    error: ReserveError,
    partial: Vec<T, A>,
    failed_value: Option<T>,
    remaining: I,
}

impl<T, A: Release, I> TryFromIterError<T, A, I> {
    /// Returns the capacity or allocation error.
    pub const fn error(&self) -> ReserveError {
        self.error
    }

    /// Returns the constructed prefix and its allocator handle.
    pub const fn partial(&self) -> &Vec<T, A> {
        &self.partial
    }

    /// Returns the item that could not be inserted, if any.
    pub const fn failed_value(&self) -> Option<&T> {
        self.failed_value.as_ref()
    }

    /// Returns the unconsumed iterator.
    pub const fn remaining(&self) -> &I {
        &self.remaining
    }

    /// Recovers all named parts of the failed construction.
    pub fn into_parts(self) -> TryFromIterParts<T, A, I> {
        TryFromIterParts {
            error: self.error,
            partial: self.partial,
            failed_value: self.failed_value,
            remaining: self.remaining,
        }
    }
}

/// A seed that deserializes a sequence into an allocator-aware vector.
#[cfg(feature = "serde")]
pub struct VecDeserializeSeed<T, A: Release> {
    allocator: A,
    marker: PhantomData<fn() -> T>,
}

#[cfg(feature = "serde")]
struct VecVisitor<T, A: Release> {
    allocator: A,
    marker: PhantomData<fn() -> T>,
}

impl<T, A: Release> Vec<T, A> {
    /// Creates an empty collection without requesting storage.
    pub fn new_in(allocator: A) -> Self {
        Self {
            buffer: RawBuffer::new(allocator),
            len: 0,
        }
    }

    /// Creates an empty collection with at least `capacity` element slots.
    pub fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        let buffer = RawBuffer::try_with_capacity(capacity, allocator)?;
        Ok(Self { buffer, len: 0 })
    }

    /// Builds a vector from an iterator while retaining its prefix and remainder on failure.
    pub fn try_from_iter_in<I>(
        input: I,
        allocator: A,
    ) -> Result<Self, TryFromIterError<T, A, I::IntoIter>>
    where
        I: IntoIterator<Item = T>,
    {
        let mut remaining = input.into_iter();
        let mut values = Self::new_in(allocator);
        if let Err(error) = values.try_reserve(remaining.size_hint().0) {
            return Err(TryFromIterError {
                error,
                partial: values,
                failed_value: None,
                remaining,
            });
        }
        while let Some(value) = remaining.next() {
            if let Err(error) = values.try_push(value) {
                return Err(TryFromIterError {
                    error: error.error(),
                    partial: values,
                    failed_value: Some(error.into_value()),
                    remaining,
                });
            }
        }
        Ok(values)
    }

    /// Returns the number of initialized elements owned by this collection.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns the number of elements that fit without another allocation.
    pub const fn capacity(&self) -> usize {
        self.buffer.capacity()
    }

    /// Reports whether the collection contains no elements.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the allocator handle held by this collection.
    pub const fn allocator(&self) -> &A {
        self.buffer.allocator()
    }

    /// Returns the initialized elements as a shared slice.
    #[inline]
    pub fn as_slice(&self) -> &[T] {
        // SAFETY: The buffer is aligned and live when non-empty; `len` is advanced only after a
        // value is initialized and never exceeds its element capacity (C1–C3, C7, C11).
        unsafe { slice::from_raw_parts(self.buffer.as_ptr(), self.len) }
    }

    /// Returns the initialized elements as an exclusive slice.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: `&mut self` excludes all other access, and the representation invariant says
        // that exactly the first `len` elements are initialized (C1–C3, C7, C11).
        unsafe { slice::from_raw_parts_mut(self.buffer.as_mut_ptr(), self.len) }
    }

    /// Returns the element at `index`, if it is initialized.
    #[inline]
    pub fn get(&self, index: usize) -> Option<&T> {
        self.as_slice().get(index)
    }

    /// Returns the element at `index` as an exclusive reference, if present.
    pub fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        self.as_mut_slice().get_mut(index)
    }

    /// Returns the first element, if present.
    pub fn first(&self) -> Option<&T> {
        self.as_slice().first()
    }

    /// Returns the last element, if present.
    pub fn last(&self) -> Option<&T> {
        self.as_slice().last()
    }

    /// Reserves enough space for `additional` elements using geometric growth.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        let required = self
            .len
            .checked_add(additional)
            .ok_or(ReserveError::CapacityOverflow)?;
        if required <= self.capacity() {
            return Ok(());
        }
        if size_of::<T>() == 0 {
            return Ok(());
        }
        let maximum = isize::MAX as usize / size_of::<T>();
        if required > maximum {
            return Err(ReserveError::CapacityOverflow);
        }
        let doubled = self.capacity().checked_mul(2).unwrap_or(maximum);
        let candidate = doubled.max(4).min(maximum).max(required);
        self.resize_storage(candidate)
    }

    /// Reserves exactly the minimum additional capacity required by the request.
    pub fn try_reserve_exact(&mut self, additional: usize) -> Result<(), ReserveError> {
        let required = self
            .len
            .checked_add(additional)
            .ok_or(ReserveError::CapacityOverflow)?;
        if required <= self.capacity() || size_of::<T>() == 0 {
            return Ok(());
        }
        let maximum = isize::MAX as usize / size_of::<T>();
        if required > maximum {
            return Err(ReserveError::CapacityOverflow);
        }
        self.resize_storage(required)
    }

    fn resize_storage(&mut self, capacity: usize) -> Result<(), ReserveError> {
        // SAFETY: `self.len` describes the initialized prefix exclusively owned by this Vec; raw
        // storage performs an allocate-move-release transaction and preserves it on failure.
        unsafe { self.buffer.try_set_capacity(capacity, self.len) }
    }

    /// Appends `value`, returning it with the error if capacity growth fails.
    pub fn try_push(&mut self, value: T) -> Result<(), PushError<T>> {
        let Some(new_len) = self.len.checked_add(1) else {
            return Err(PushError {
                error: ReserveError::CapacityOverflow,
                value,
            });
        };
        if new_len > self.capacity()
            && let Err(error) = self.try_reserve(1)
        {
            return Err(PushError { error, value });
        }
        if size_of::<T>() == 0 {
            forget(value);
            self.len = new_len;
            return Ok(());
        }
        // SAFETY: Reserve guarantees a free slot at `len`; writing it before increasing `len`
        // preserves the initialized-prefix invariant (C1–C3, C7, C11).
        unsafe { self.buffer.as_mut_ptr().add(self.len).write(value) };
        self.len = new_len;
        Ok(())
    }

    /// Appends a copied slice after reserving once, leaving the vector unchanged on failure.
    pub fn try_extend_from_slice(&mut self, values: &[T]) -> Result<(), ReserveError>
    where
        T: Copy,
    {
        let new_len = self
            .len
            .checked_add(values.len())
            .ok_or(ReserveError::CapacityOverflow)?;
        self.try_reserve(values.len())?;
        if size_of::<T>() != 0 && !values.is_empty() {
            // SAFETY: Reserve guarantees writable slots for the whole suffix, and the safe borrow
            // rules prevent `values` from overlapping this exclusively borrowed vector.
            unsafe {
                copy_nonoverlapping(
                    values.as_ptr(),
                    self.buffer.as_mut_ptr().add(self.len),
                    values.len(),
                )
            };
        }
        self.len = new_len;
        Ok(())
    }

    /// Removes and returns the last element, if present.
    #[inline]
    pub fn pop(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        // SAFETY: The decremented length excludes the former last element, which remains
        // initialized and is transferred to the caller exactly once (C5–C7, C11).
        Some(unsafe { self.buffer.as_mut_ptr().add(self.len).read() })
    }

    /// Inserts `value` at `index`, returning it unchanged on an invalid index or allocation error.
    pub fn try_insert(&mut self, index: usize, value: T) -> Result<(), InsertError<T>> {
        if index > self.len {
            return Err(InsertError {
                error: InsertErrorKind::OutOfBounds {
                    index,
                    len: self.len,
                },
                value,
            });
        }
        if let Err(error) = self.try_reserve(1) {
            return Err(InsertError {
                error: InsertErrorKind::Reserve(error),
                value,
            });
        }
        if size_of::<T>() == 0 {
            forget(value);
            self.len += 1;
            return Ok(());
        }
        // SAFETY: The reserved destination range is large enough; `ptr::copy` permits the
        // overlapping right shift and the input write has no panic point (C1–C3, C7, C11).
        unsafe {
            let pointer = self.buffer.as_mut_ptr();
            copy(pointer.add(index), pointer.add(index + 1), self.len - index);
            pointer.add(index).write(value);
        }
        self.len += 1;
        Ok(())
    }

    /// Inserts a copied slice after reserving once, leaving the vector unchanged on failure.
    pub fn try_insert_from_slice(
        &mut self,
        index: usize,
        values: &[T],
    ) -> Result<(), InsertErrorKind>
    where
        T: Copy,
    {
        if index > self.len {
            return Err(InsertErrorKind::OutOfBounds {
                index,
                len: self.len,
            });
        }
        let new_len = self
            .len
            .checked_add(values.len())
            .ok_or(InsertErrorKind::Reserve(ReserveError::CapacityOverflow))?;
        self.try_reserve(values.len())
            .map_err(InsertErrorKind::Reserve)?;
        if size_of::<T>() != 0 && !values.is_empty() {
            // SAFETY: Reserve guarantees enough space, `copy` permits the overlapping suffix
            // shift, and the safe borrow rules keep `values` outside this vector's storage.
            unsafe {
                let pointer = self.buffer.as_mut_ptr();
                copy(
                    pointer.add(index),
                    pointer.add(index + values.len()),
                    self.len - index,
                );
                copy_nonoverlapping(values.as_ptr(), pointer.add(index), values.len());
            }
        }
        self.len = new_len;
        Ok(())
    }

    /// Removes and returns the element at `index`, or `None` when out of bounds.
    pub fn try_remove(&mut self, index: usize) -> Option<T> {
        if index >= self.len {
            return None;
        }
        let value = if size_of::<T>() == 0 {
            // SAFETY: The dangling pointer is aligned and valid for a zero-sized read; decrementing
            // the logical count transfers this element's destructor ownership (C5–C7, C11).
            unsafe { self.buffer.as_mut_ptr().read() }
        } else {
            // SAFETY: `index < len` identifies an initialized element. `ptr::copy` shifts the
            // initialized suffix over the hole with overlap permitted (C5–C7, C11).
            unsafe {
                let pointer = self.buffer.as_mut_ptr();
                let value = read(pointer.add(index));
                copy(
                    pointer.add(index + 1),
                    pointer.add(index),
                    self.len - index - 1,
                );
                value
            }
        };
        self.len -= 1;
        Some(value)
    }

    /// Removes the indexed element by replacing it with the final element.
    pub fn try_swap_remove(&mut self, index: usize) -> Option<T> {
        if index >= self.len {
            return None;
        }
        let last = self.len - 1;
        let value = if size_of::<T>() == 0 {
            // SAFETY: A zero-sized value can be read from its aligned dangling pointer; the
            // logical length tracks its independent destructor ownership (C5–C7, C11).
            unsafe { self.buffer.as_mut_ptr().read() }
        } else {
            // SAFETY: Both indices are initialized; moving the final element into the hole does
            // not overlap unless the indices are equal, which is handled separately (C5–C7, C11).
            unsafe {
                let pointer = self.buffer.as_mut_ptr();
                let value = read(pointer.add(index));
                if index != last {
                    pointer.add(index).write(read(pointer.add(last)));
                }
                value
            }
        };
        self.len -= 1;
        Some(value)
    }

    /// Drops elements from the end until `len` remains.
    pub fn truncate(&mut self, len: usize) {
        while self.len > len {
            self.len -= 1;
            // SAFETY: Length is reduced before invoking user Drop, so unwinding cannot retry this
            // element; the remaining prefix stays valid (C5–C7, C11).
            unsafe { self.buffer.as_mut_ptr().add(self.len).drop_in_place() };
        }
    }

    /// Drops all initialized elements while retaining the backing allocation.
    pub fn clear(&mut self) {
        self.truncate(0);
    }

    /// Releases excess capacity, preserving the collection if a smaller block cannot be allocated.
    pub fn try_shrink_to_fit(&mut self) -> Result<(), ReserveError> {
        if size_of::<T>() == 0 || self.len == self.capacity() {
            return Ok(());
        }
        self.resize_storage(self.len)
    }

    /// Extends from an iterator, preserving committed elements and returning the failed value.
    pub fn try_extend<I: Iterator<Item = T>>(&mut self, input: &mut I) -> Result<(), PushError<T>> {
        for value in input.by_ref() {
            self.try_push(value)?;
        }
        Ok(())
    }

    /// Clones this vector into a cloned allocator handle's domain.
    pub fn try_clone(&self) -> Result<Self, ReserveError>
    where
        T: Clone,
        A: Clone,
    {
        self.try_clone_in(self.allocator().clone())
    }

    /// Clones this collection into a distinct allocator domain.
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Vec<T, B>, ReserveError>
    where
        T: Clone,
    {
        let mut clone = Vec::try_with_capacity_in(self.len, allocator)?;
        // SAFETY: The new raw buffer has `self.len` writable slots, including the aligned dangling
        // pointer case for ZSTs; the guard owns each cloned prefix until disarmed (C1–C3, C7, C11).
        let mut guard =
            unsafe { InitGuard::new(NonNull::new_unchecked(clone.buffer.as_mut_ptr()), self.len) };
        for value in self.as_slice() {
            if let Err(value) = guard.try_push(value.clone()) {
                drop(value);
                return Err(ReserveError::CapacityOverflow);
            }
        }
        clone.len = guard.disarm();
        Ok(clone)
    }

    /// Returns an iterator over shared references to initialized elements.
    pub fn iter(&self) -> slice::Iter<'_, T> {
        self.as_slice().iter()
    }

    /// Appends an element and panics if the fallible operation cannot reserve storage.
    #[cfg(feature = "panic-api")]
    pub fn push(&mut self, value: T) {
        if let Err(_error) = self.try_push(value) {
            panic!("allocx: Vec::push failed");
        }
    }

    /// Inserts an element and panics if the index is invalid or storage cannot be reserved.
    #[cfg(feature = "panic-api")]
    pub fn insert(&mut self, index: usize, value: T) {
        if let Err(_error) = self.try_insert(index, value) {
            panic!("allocx: Vec::insert failed");
        }
    }
}

impl<T, A: Release> Drop for Vec<T, A> {
    fn drop(&mut self) {
        while self.len > 0 {
            self.len -= 1;
            // SAFETY: The length is reduced before user code runs; if Drop unwinds, the raw-buffer
            // field still releases its block and no element is retried (C5–C7, C11).
            unsafe { self.buffer.as_mut_ptr().add(self.len).drop_in_place() };
        }
    }
}

impl<T, A: Release> Deref for Vec<T, A> {
    type Target = [T];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl<T, A: Release> DerefMut for Vec<T, A> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_mut_slice()
    }
}

#[cfg(feature = "serde")]
impl<T, A: Release> VecDeserializeSeed<T, A> {
    /// Creates a sequence seed that owns the supplied allocator handle.
    pub const fn new(allocator: A) -> Self {
        Self {
            allocator,
            marker: PhantomData,
        }
    }
}

#[cfg(feature = "serde")]
impl<'de, T, A> DeserializeSeed<'de> for VecDeserializeSeed<T, A>
where
    T: Deserialize<'de>,
    A: Release,
{
    type Value = Vec<T, A>;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_seq(VecVisitor {
            allocator: self.allocator,
            marker: PhantomData,
        })
    }
}

#[cfg(feature = "serde")]
impl<'de, T, A> Visitor<'de> for VecVisitor<T, A>
where
    T: Deserialize<'de>,
    A: Release,
{
    type Value = Vec<T, A>;

    fn expecting(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("a sequence")
    }

    fn visit_seq<Access>(self, mut sequence: Access) -> Result<Self::Value, Access::Error>
    where
        Access: SeqAccess<'de>,
    {
        let mut values = Vec::new_in(self.allocator);
        while let Some(value) = sequence.next_element::<T>()? {
            if let Err(error) = values.try_push(value) {
                return Err(<Access::Error as DeError>::custom(error.error()));
            }
        }
        Ok(values)
    }
}

#[cfg(feature = "serde")]
impl<T, A> Serialize for Vec<T, A>
where
    T: Serialize,
    A: Release,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut sequence = serializer.serialize_seq(Some(self.len()))?;
        for value in self.as_slice() {
            sequence.serialize_element(value)?;
        }
        sequence.end()
    }
}

impl<T, A: Release> Borrow<[T]> for Vec<T, A> {
    fn borrow(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, A: Release> BorrowMut<[T]> for Vec<T, A> {
    fn borrow_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T, A: Release> Iterator for IntoIter<T, A> {
    type Item = T;

    fn next(&mut self) -> Option<Self::Item> {
        if self.front == self.back {
            return None;
        }
        let index = self.front;
        self.front += 1;
        // SAFETY: The cursors select one initialized element and advance before ownership leaves
        // the iterator, so Drop will not read it again (C5–C7, C11).
        Some(unsafe { self.buffer.as_mut_ptr().add(index).read() })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.back - self.front;
        (remaining, Some(remaining))
    }
}

impl<T, A: Release> DoubleEndedIterator for IntoIter<T, A> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.front == self.back {
            return None;
        }
        self.back -= 1;
        // SAFETY: The back cursor is moved inward before the unique initialized element is read.
        Some(unsafe { self.buffer.as_mut_ptr().add(self.back).read() })
    }
}

impl<T, A: Release> ExactSizeIterator for IntoIter<T, A> {}

impl<T, A: Release> FusedIterator for IntoIter<T, A> {}

impl<T, A: Release> Drop for IntoIter<T, A> {
    fn drop(&mut self) {
        while self.front < self.back {
            let index = self.front;
            self.front += 1;
            // SAFETY: Advancing first avoids retrying a panicking destructor; the raw buffer field
            // then releases the backing block during unwind (C5–C7, C11).
            unsafe { self.buffer.as_mut_ptr().add(index).drop_in_place() };
        }
    }
}

impl<T, A: Release> IntoIterator for Vec<T, A> {
    type Item = T;
    type IntoIter = IntoIter<T, A>;

    fn into_iter(self) -> Self::IntoIter {
        let collection = ManuallyDrop::new(self);
        // SAFETY: `ManuallyDrop` suppresses Vec::drop; this is the sole move of its raw owner, and
        // the iterator assumes responsibility for dropping the initialized range and block.
        let buffer = unsafe { read(&collection.buffer) };
        IntoIter {
            buffer,
            front: 0,
            back: collection.len,
        }
    }
}

impl<'a, T, A: Release> IntoIterator for &'a Vec<T, A> {
    type Item = &'a T;
    type IntoIter = slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T, A: Release> IntoIterator for &'a mut Vec<T, A> {
    type Item = &'a mut T;
    type IntoIter = slice::IterMut<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.as_mut_slice().iter_mut()
    }
}
