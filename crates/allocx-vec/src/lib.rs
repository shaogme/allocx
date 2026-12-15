//! A fallible contiguous vector backed by an explicitly supplied allocator.
//! The crate is `no_std` and does not select a global or default allocator.
//! `Vec` dereferences to its initialized slice; iterator construction and cloning stay fallible.
//! The optional `serde` feature adds sequence serialization and allocator-aware deserialization.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

mod range;

use core::{
    borrow::{Borrow, BorrowMut},
    convert::Infallible,
    hash::{Hash, Hasher},
    iter::FusedIterator,
    mem::{ManuallyDrop, forget, size_of},
    ops::{Deref, DerefMut, Range},
    ptr::{NonNull, copy, copy_nonoverlapping, read, swap_nonoverlapping},
    slice,
};

use allocx_core::{
    AllocatorAware, BuildInError, CollectError, CollectParts, InitGuard, NewIn, RawBuffer, Release,
    ReserveError, TryClone, TryCloneIn, TryExtend, TryFromBorrowedIn, TryFromIterIn, TryInsertAt,
    TryPush, TryReserve, TryWithCapacityIn,
};
pub use allocx_core::{CloneBuildError, InsertError, InsertErrorKind, PushError};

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

pub use range::{Drain, RangeError, SpliceError};

/// The capacity preference for one call to [`Vec::try_reserve_with`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum Growth {
    /// Use the normal geometric preference (currently doubling).
    #[default]
    Default,
    /// Request only the required capacity. Frequent small growth may copy quadratically.
    Exact,
    /// Prefer the current capacity plus half of it, rounded up.
    ThreeHalves,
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

/// A failed iterator construction retaining the prefix, rejected item and tail.
pub type TryFromIterError<T, A, I> = CollectError<Vec<T, A>, Option<T>, I>;
/// Named resources recovered from a failed iterator construction.
pub type TryFromIterParts<T, A, I> = CollectParts<Vec<T, A>, Option<T>, I>;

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

impl<T, A: Release> AllocatorAware for Vec<T, A> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<T: Clone, A: Release> TryCloneIn for Vec<T, A> {
    type Cloned<B: Release> = Vec<T, B>;

    fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Self::Cloned<B>, ReserveError> {
        Vec::clone_slice_in(self.as_slice(), allocator)
    }
}

impl<T: Clone, A: Release + Clone> TryClone for Vec<T, A> {
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        <Self as TryCloneIn>::try_clone_in(self, self.allocator().clone())
    }
}

impl<T, A: Release> NewIn for Vec<T, A> {
    fn new_in(allocator: A) -> Self {
        Self::new_in(allocator)
    }
}

impl<T, A: Release> TryWithCapacityIn for Vec<T, A> {
    fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_in(capacity, allocator)
    }
}

impl<T, A: Release> TryReserve for Vec<T, A> {
    fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve(additional)
    }
}

impl<T, A: Release> TryInsertAt<T> for Vec<T, A> {
    fn try_insert_at(&mut self, index: usize, value: T) -> Result<(), InsertError<T>> {
        self.try_insert(index, value)
    }
}

impl<T, A: Release> TryPush<T> for Vec<T, A> {
    fn try_push(&mut self, value: T) -> Result<(), PushError<T>> {
        self.try_push(value)
    }
}

impl<T, A: Release> TryFromIterIn for Vec<T, A> {
    type Item = T;
    type Error<I: Iterator<Item = Self::Item>> = TryFromIterError<T, A, I>;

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

impl<T, A: Release> TryExtend<T> for Vec<T, A> {
    fn try_extend<I: Iterator<Item = T>>(&mut self, input: &mut I) -> Result<(), PushError<T>> {
        self.try_extend(input)
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release + Default> FromIterator<T> for Vec<T, A> {
    fn from_iter<I: IntoIterator<Item = T>>(input: I) -> Self {
        <Self as TryFromIterIn>::try_from_iter(input)
            .unwrap_or_else(|_| panic!("allocx: Vec::from_iter failed"))
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Extend<T> for Vec<T, A> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, input: I) {
        TryExtend::try_extend(self, &mut input.into_iter())
            .unwrap_or_else(|_| panic!("allocx: Vec::extend failed"));
    }
}

impl<'a, T: Clone, A: Release + ?Sized> TryFromBorrowedIn<[T], &'a A> for Vec<T, &'a A> {
    fn try_from_borrowed_in(value: &[T], allocator: &'a A) -> Result<Self, BuildInError<&'a A>> {
        Self::clone_slice_in(value, allocator).map_err(|error| BuildInError::new(error, allocator))
    }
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
        <Self as TryFromIterIn>::try_from_iter_in(input, allocator)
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
        self.try_reserve_with(additional, Growth::Default)
    }

    /// Reserves exactly the minimum additional capacity required by the request.
    pub fn try_reserve_exact(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve_with(additional, Growth::Exact)
    }

    /// Reserves space using a preference that applies only to this request.
    ///
    /// Geometric preferences start at four elements, subject to layout limits.
    /// A failed request is final: no fallback allocation or change in capacity.
    pub fn try_reserve_with(
        &mut self,
        additional: usize,
        growth: Growth,
    ) -> Result<(), ReserveError> {
        let required = self
            .len
            .checked_add(additional)
            .ok_or(ReserveError::CapacityOverflow)?;
        let capacity = self.capacity();
        if required <= capacity || size_of::<T>() == 0 {
            return Ok(());
        }
        let maximum = isize::MAX as usize / size_of::<T>();
        if required > maximum {
            return Err(ReserveError::CapacityOverflow);
        }
        let preferred = match growth {
            Growth::Exact => return self.resize_storage(required),
            Growth::Default => capacity.saturating_mul(2),
            Growth::ThreeHalves => capacity.saturating_add(capacity.div_ceil(2)),
        };
        self.resize_storage(preferred.max(4).min(maximum).max(required))
    }

    fn resize_storage(&mut self, capacity: usize) -> Result<(), ReserveError> {
        // SAFETY: `self.len` describes the initialized prefix exclusively owned by this Vec; raw
        // storage forwards the full mapping and only adopts the returned owner on success.
        unsafe { self.buffer.try_set_capacity(capacity, self.len) }
    }

    // Keep the allocator-specific resize transaction out of the per-item loop.
    #[cold]
    #[inline(never)]
    fn grow_for_push(&mut self) -> Result<(), ReserveError> {
        self.try_reserve(1)
    }

    /// Appends `value`, returning it with the error if capacity growth fails.
    #[inline]
    pub fn try_push(&mut self, value: T) -> Result<(), PushError<T>> {
        let Some(new_len) = self.len.checked_add(1) else {
            return Err(PushError::new(ReserveError::CapacityOverflow, value));
        };
        if new_len > self.capacity()
            && let Err(error) = self.grow_for_push()
        {
            return Err(PushError::new(error, value));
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
            return Err(InsertError::new(
                InsertErrorKind::OutOfBounds {
                    index,
                    len: self.len,
                },
                value,
            ));
        }
        if let Err(error) = self.try_reserve(1) {
            return Err(InsertError::new(InsertErrorKind::Reserve(error), value));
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

    /// Removes a half-open range without allocation, returning its values in order.
    ///
    /// Invalid bounds leave the vector unchanged. For a nonempty interior range,
    /// rotation takes linear time in the suffix starting at `range.start`. The
    /// survivors are contiguous before the drain escapes, even if it is forgotten
    /// or a destructor unwinds while dropping it.
    pub fn try_drain(&mut self, range: Range<usize>) -> Result<Drain<'_, T, A>, RangeError> {
        let old_len = self.len;
        let removed = RangeError::checked_len(&range, old_len)?;
        if removed != 0 && range.end != old_len && size_of::<T>() != 0 {
            // The checked end guarantees removed <= the suffix length.
            self.as_mut_slice()[range.start..].rotate_left(removed);
        }
        self.len -= removed;
        // SAFETY: Rotation placed all removed elements in order after the new
        // prefix. An empty range, suffix or ZST needs no physical movement.
        Ok(unsafe { Drain::from_tail(&mut self.buffer, self.len, old_len) })
    }

    /// Drains a half-open range, panicking on invalid bounds.
    #[cfg(feature = "panic-api")]
    pub fn drain(&mut self, range: Range<usize>) -> Drain<'_, T, A> {
        match self.try_drain(range) {
            Ok(drain) => drain,
            Err(_) => panic!("allocx: Vec::drain invalid bounds"),
        }
    }

    /// Immediately exchanges a half-open range with the entire contents of `exchange`.
    ///
    /// On success, `exchange` contains the removed values in their original order.
    /// Only the growing side may allocate; on error both vectors are unchanged.
    /// Elements move between domains, but each buffer stays with its own allocator.
    pub fn try_splice<B: Release>(
        &mut self,
        range: Range<usize>,
        exchange: &mut Vec<T, B>,
    ) -> Result<(), SpliceError> {
        let removed = RangeError::checked_len(&range, self.len).map_err(SpliceError::Range)?;
        let added = exchange.len;
        let new_len = (self.len - removed)
            .checked_add(added)
            .ok_or(SpliceError::Reserve(ReserveError::CapacityOverflow))?;
        if added > removed {
            self.try_reserve(added - removed)
                .map_err(SpliceError::Reserve)?;
        } else if removed > added {
            exchange
                .try_reserve(removed - added)
                .map_err(SpliceError::ExchangeReserve)?;
        }

        if size_of::<T>() != 0 {
            let tail = self.len - range.end;
            let start = range.start;
            let end = new_len - tail;
            let dst = self.buffer.as_mut_ptr();
            let src = exchange.buffer.as_mut_ptr();
            // SAFETY: Both bases were obtained after the sole possible resize.
            // The checked range and capacities cover [start, range.end), [start,
            // end), both tail placements and both exchange lengths. Independent
            // live buffers cannot alias. Only a tail shift may overlap itself.
            // Stale copies are retired by the two length stores; no user code,
            // allocator operation or fallible step runs during the transfer.
            unsafe {
                swap_nonoverlapping(dst.add(start), src, removed.min(added));
                if added > removed {
                    copy(dst.add(range.end), dst.add(end), tail);
                    copy_nonoverlapping(src.add(removed), dst.add(range.end), added - removed);
                } else if removed > added {
                    copy_nonoverlapping(dst.add(end), src.add(added), removed - added);
                    copy(dst.add(range.end), dst.add(end), tail);
                }
            }
        }
        self.len = new_len;
        exchange.len = removed;
        Ok(())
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
        <Self as TryClone>::try_clone(self)
    }

    /// Clones this collection into the supplied allocator domain.
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Vec<T, B>, ReserveError>
    where
        T: Clone,
    {
        <Self as TryCloneIn>::try_clone_in(self, allocator)
    }

    /// Copies each element with a fallible callback, reserving the outer storage once.
    ///
    /// An outer reserve failure invokes no callbacks. On element failure or unwind only
    /// the initialized destination prefix is dropped; the source is still owned by the caller.
    pub fn try_clone_with_in<B, F, E>(
        &self,
        allocator: B,
        copy: F,
    ) -> Result<Vec<T, B>, CloneBuildError<E>>
    where
        B: Release,
        F: FnMut(&T) -> Result<T, E>,
    {
        Vec::clone_slice_with(self.as_slice(), allocator, copy)
    }

    fn clone_slice_in(source: &[T], allocator: A) -> Result<Self, ReserveError>
    where
        T: Clone,
    {
        Self::clone_slice_with(source, allocator, |value| {
            Ok::<T, Infallible>(value.clone())
        })
        .map_err(|error| match error {
            CloneBuildError::Reserve(error) => error,
            CloneBuildError::Element { cause, .. } => match cause {},
        })
    }

    fn clone_slice_with<F, E>(
        source: &[T],
        allocator: A,
        mut copy: F,
    ) -> Result<Self, CloneBuildError<E>>
    where
        F: FnMut(&T) -> Result<T, E>,
    {
        let mut clone = Self::try_with_capacity_in(source.len(), allocator)
            .map_err(CloneBuildError::Reserve)?;
        // SAFETY: The buffer has source.len() writable slots (an aligned dangling pointer
        // for ZSTs). The guard owns precisely the initialized prefix until disarmed (C1–C3, C7, C11).
        let mut guard = unsafe {
            InitGuard::new(
                NonNull::new_unchecked(clone.buffer.as_mut_ptr()),
                source.len(),
            )
        };
        for (index, value) in source.iter().enumerate() {
            let value = copy(value).map_err(|cause| CloneBuildError::Element { index, cause })?;
            if let Err(value) = guard.try_push(value) {
                drop(value);
                return Err(CloneBuildError::Reserve(ReserveError::CapacityOverflow));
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

impl<T: PartialEq, A: Release, B: Release> PartialEq<Vec<T, B>> for Vec<T, A> {
    fn eq(&self, other: &Vec<T, B>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Eq, A: Release> Eq for Vec<T, A> {}

impl<T: Hash, A: Release> Hash for Vec<T, A> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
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
