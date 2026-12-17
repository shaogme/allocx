//! A fallible contiguous vector backed by an explicitly supplied allocator.
//! The crate is `no_std` and does not select a global or default allocator.
//! `Vec` dereferences to its initialized slice; iterator construction and cloning stay fallible.
//! The optional `serde` feature adds sequence serialization and allocator-aware deserialization.
#![no_std]
#![forbid(unsafe_code)]

mod range;

pub use allocx_core::{CloneBuildError, InsertError, InsertErrorKind, PushError};
pub use range::{Drain, IntoIter, RangeError, SpliceError};

use core::{
    borrow::{Borrow, BorrowMut},
    convert::Infallible,
    hash::{Hash, Hasher},
    mem::size_of,
    ops::{Deref, DerefMut, Range},
    slice,
};

use allocx_core::{
    AllocRequest, AllocatorAware, BuildInError, CollectError, CollectParts, NewIn, Release,
    ReserveError, TryClone, TryCloneIn, TryExtend, TryFromBorrowedIn, TryFromIterIn, TryInsertAt,
    TryPush, TryReserve, TryWithCapacityIn,
    typed::{Exact, Granted, Mode, PrefixImpl},
};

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

/// A fallible contiguous collection that owns its allocator handle.
pub struct VecImpl<T, A: Release, M: Mode<A>> {
    owner: PrefixImpl<T, A, M>,
}

/// A vector using only its exact request, even on grant-capable allocators.
pub type Vec<T, A> = VecImpl<T, A, Exact>;

/// An opt-in vector. Capacity counts complete authorized elements, but
/// routing and repayment use the original request. No size probing occurs.
pub type GrantedVec<T, A> = VecImpl<T, A, Granted>;

/// A failed iterator construction retaining the prefix, rejected item and tail.
pub type TryFromIterError<T, A, I, M = Exact> = CollectError<VecImpl<T, A, M>, Option<T>, I>;
/// Named resources recovered from a failed iterator construction.
pub type TryFromIterParts<T, A, I, M = Exact> = CollectParts<VecImpl<T, A, M>, Option<T>, I>;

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

impl<T, A: Release, M: Mode<A>> AllocatorAware for VecImpl<T, A, M> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<T: Clone, A: Release, M: Mode<A>> TryCloneIn for VecImpl<T, A, M> {
    type Cloned<B: Release> = Vec<T, B>;

    fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Self::Cloned<B>, ReserveError> {
        Vec::clone_slice_in(self.as_slice(), allocator)
    }
}

impl<T: Clone, A: Release + Clone, M: Mode<A>> TryClone for VecImpl<T, A, M> {
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        Self::clone_slice_in(self.as_slice(), self.allocator().clone())
    }
}

impl<T, A: Release, M: Mode<A>> NewIn for VecImpl<T, A, M> {
    fn new_in(allocator: A) -> Self {
        Self::new_in(allocator)
    }
}

impl<T, A: Release, M: Mode<A>> TryWithCapacityIn for VecImpl<T, A, M> {
    fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_in(capacity, allocator)
    }
}

impl<T, A: Release, M: Mode<A>> TryReserve for VecImpl<T, A, M> {
    fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve(additional)
    }
}

impl<T, A: Release, M: Mode<A>> TryInsertAt<T> for VecImpl<T, A, M> {
    fn try_insert_at(&mut self, index: usize, value: T) -> Result<(), InsertError<T>> {
        self.try_insert(index, value)
    }
}

impl<T, A: Release, M: Mode<A>> TryPush<T> for VecImpl<T, A, M> {
    fn try_push(&mut self, value: T) -> Result<(), PushError<T>> {
        self.try_push(value)
    }
}

impl<T, A: Release, M: Mode<A>> TryFromIterIn for VecImpl<T, A, M> {
    type Item = T;
    type Error<I: Iterator<Item = Self::Item>> = TryFromIterError<T, A, I, M>;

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

impl<T, A: Release, M: Mode<A>> TryExtend<T> for VecImpl<T, A, M> {
    fn try_extend<I: Iterator<Item = T>>(&mut self, input: &mut I) -> Result<(), PushError<T>> {
        self.try_extend(input)
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release + Default, M: Mode<A>> FromIterator<T> for VecImpl<T, A, M> {
    fn from_iter<I: IntoIterator<Item = T>>(input: I) -> Self {
        <Self as TryFromIterIn>::try_from_iter(input)
            .unwrap_or_else(|_| panic!("allocx: Vec::from_iter failed"))
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release, M: Mode<A>> Extend<T> for VecImpl<T, A, M> {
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

// Checked positions and successful preflight guarantee the owner can commit.
// A rejected commit is a library bug, never a recoverable reservation error.
#[inline]
fn require_reserved(committed: bool) {
    assert!(committed, "invalid reserved vector operation");
}

impl<T, A: Release, M: Mode<A>> VecImpl<T, A, M> {
    /// Creates an empty collection without requesting storage.
    pub fn new_in(allocator: A) -> Self {
        Self {
            owner: PrefixImpl::new(allocator),
        }
    }

    /// Creates an empty collection with at least `capacity` element slots.
    pub fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        let owner = PrefixImpl::try_with_capacity_recovering_allocator(capacity, allocator)
            .map_err(|(error, _)| error)?;
        Ok(Self { owner })
    }

    /// Builds a vector from an iterator while retaining its prefix and remainder on failure.
    pub fn try_from_iter_in<I>(
        input: I,
        allocator: A,
    ) -> Result<Self, TryFromIterError<T, A, I::IntoIter, M>>
    where
        I: IntoIterator<Item = T>,
    {
        <Self as TryFromIterIn>::try_from_iter_in(input, allocator)
    }

    /// Returns the number of initialized elements owned by this collection.
    pub const fn len(&self) -> usize {
        self.owner.len()
    }

    /// Returns the number of elements that fit without another allocation.
    pub const fn capacity(&self) -> usize {
        self.owner.capacity()
    }

    /// The active exact byte request, absent for empty storage and ZSTs.
    pub const fn request(&self) -> Option<AllocRequest> {
        self.owner.request()
    }

    /// Accessible storage in bytes, not an initialized byte count.
    pub const fn granted_len(&self) -> usize {
        self.owner.granted_len()
    }

    /// Element count represented by the exact request before optional excess.
    pub const fn requested_capacity(&self) -> usize {
        match self.request() {
            Some(request) => request.layout().size() / size_of::<T>(),
            None => self.capacity(),
        }
    }

    /// Explicitly opts the destination into excess capacity.
    /// By contrast, TryCloneIn always constructs an ordinary exact vector.
    pub fn try_clone_granted_in<B: Release>(
        &self,
        allocator: B,
    ) -> Result<GrantedVec<T, B>, ReserveError>
    where
        T: Clone,
    {
        GrantedVec::clone_slice_in(self.as_slice(), allocator)
    }

    /// Reports whether the collection contains no elements.
    pub const fn is_empty(&self) -> bool {
        self.owner.is_empty()
    }

    /// Returns the allocator handle held by this collection.
    pub const fn allocator(&self) -> &A {
        self.owner.allocator()
    }

    /// Returns the initialized elements as a shared slice.
    #[inline]
    pub fn as_slice(&self) -> &[T] {
        self.owner.as_slice()
    }

    /// Returns the initialized elements as an exclusive slice.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        self.owner.as_mut_slice()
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
            .len()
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
        // Optional excess is not a geometric growth base. In particular,
        // a 128-element request granted 170 slots grows to 256, not 340.
        let capacity = self.requested_capacity();
        let preferred = match growth {
            Growth::Exact => return self.resize_storage(required),
            Growth::Default => capacity.saturating_mul(2),
            Growth::ThreeHalves => capacity.saturating_add(capacity.div_ceil(2)),
        };
        self.owner.try_set_capacity_with_ceiling(
            preferred.max(4).min(maximum).max(required),
            isize::MAX as usize,
        )
    }

    fn resize_storage(&mut self, capacity: usize) -> Result<(), ReserveError> {
        self.owner.try_set_capacity(capacity)
    }

    // Keep growth and recovery of the input off the successful push path.
    #[cold]
    #[inline(never)]
    fn grow_and_push(&mut self, value: T) -> Result<(), PushError<T>> {
        if let Err(error) = self.try_reserve(1) {
            return Err(PushError::new(error, value));
        }
        self.owner
            .try_push_reserved(value)
            .map_err(|value| PushError::new(ReserveError::CapacityOverflow, value))
    }

    /// Appends `value`, returning it with the error if capacity growth fails.
    #[inline(always)]
    pub fn try_push(&mut self, value: T) -> Result<(), PushError<T>> {
        match self.owner.try_push_reserved(value) {
            Ok(()) => Ok(()),
            Err(value) => self.grow_and_push(value),
        }
    }

    /// Appends a copied slice after reserving once, leaving the vector unchanged on failure.
    pub fn try_extend_from_slice(&mut self, values: &[T]) -> Result<(), ReserveError>
    where
        T: Copy,
    {
        self.try_reserve(values.len())?;
        require_reserved(self.owner.insert_copy_reserved(self.len(), values));
        Ok(())
    }

    /// Removes and returns the last element, if present.
    #[inline]
    pub fn pop(&mut self) -> Option<T> {
        self.owner.pop()
    }

    /// Inserts `value` at `index`, returning it unchanged on an invalid index or allocation error.
    pub fn try_insert(&mut self, index: usize, value: T) -> Result<(), InsertError<T>> {
        if index > self.len() {
            return Err(InsertError::new(
                InsertErrorKind::OutOfBounds {
                    index,
                    len: self.len(),
                },
                value,
            ));
        }
        if let Err(error) = self.try_reserve(1) {
            return Err(InsertError::new(InsertErrorKind::Reserve(error), value));
        }
        require_reserved(self.owner.insert_reserved(index, value).is_ok());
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
        if index > self.len() {
            return Err(InsertErrorKind::OutOfBounds {
                index,
                len: self.len(),
            });
        }
        self.try_reserve(values.len())
            .map_err(InsertErrorKind::Reserve)?;
        require_reserved(self.owner.insert_copy_reserved(index, values));
        Ok(())
    }

    /// Removes and returns the element at `index`, or `None` when out of bounds.
    pub fn try_remove(&mut self, index: usize) -> Option<T> {
        self.owner.remove(index)
    }

    /// Removes the indexed element by replacing it with the final element.
    pub fn try_swap_remove(&mut self, index: usize) -> Option<T> {
        self.owner.swap_remove(index)
    }

    /// Removes a half-open range without allocation, returning its values in order.
    ///
    /// Invalid bounds leave the vector unchanged. For a nonempty interior range,
    /// rotation takes linear time in the suffix starting at `range.start`. The
    /// survivors are contiguous before the drain escapes, even if it is forgotten
    /// or a destructor unwinds while dropping it.
    pub fn try_drain(&mut self, range: Range<usize>) -> Result<Drain<'_, T, A, M>, RangeError> {
        let old_len = self.len();
        let removed = RangeError::checked_len(&range, old_len)?;
        if removed != 0 && range.end != old_len && size_of::<T>() != 0 {
            // The checked end guarantees removed <= the suffix length.
            self.as_mut_slice()[range.start..].rotate_left(removed);
        }
        let tail = self
            .owner
            .take_tail(old_len - removed)
            .expect("checked range fits");
        Ok(Drain::new(tail))
    }

    /// Drains a half-open range, panicking on invalid bounds.
    #[cfg(feature = "panic-api")]
    pub fn drain(&mut self, range: Range<usize>) -> Drain<'_, T, A, M> {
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
    pub fn try_splice<B: Release, N: Mode<B>>(
        &mut self,
        range: Range<usize>,
        exchange: &mut VecImpl<T, B, N>,
    ) -> Result<(), SpliceError> {
        let removed = RangeError::checked_len(&range, self.len()).map_err(SpliceError::Range)?;
        let added = exchange.len();
        if added > removed {
            self.try_reserve(added - removed)
                .map_err(SpliceError::Reserve)?;
        } else if removed > added {
            exchange
                .try_reserve(removed - added)
                .map_err(SpliceError::ExchangeReserve)?;
        }

        // A rejection here would violate the reservation invariant, not
        // represent an ordinary failure after capacity has already changed.
        require_reserved(self.owner.exchange_reserved(range, &mut exchange.owner));
        Ok(())
    }

    /// Drops elements from the end until `len` remains.
    pub fn truncate(&mut self, len: usize) {
        self.owner.truncate(len);
    }

    /// Drops all initialized elements while retaining the backing allocation.
    pub fn clear(&mut self) {
        self.truncate(0);
    }

    /// Releases excess capacity, preserving the collection if a smaller block cannot be allocated.
    pub fn try_shrink_to_fit(&mut self) -> Result<(), ReserveError> {
        if size_of::<T>() == 0 || self.len() == self.capacity() {
            return Ok(());
        }
        self.resize_storage(self.len())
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
        for (index, value) in source.iter().enumerate() {
            let value = copy(value).map_err(|cause| CloneBuildError::Element { index, cause })?;
            if let Err(value) = clone.owner.try_push_reserved(value) {
                drop(value);
                return Err(CloneBuildError::Reserve(ReserveError::CapacityOverflow));
            }
        }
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

impl<T, A: Release, M: Mode<A>> Deref for VecImpl<T, A, M> {
    type Target = [T];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl<T, A: Release, M: Mode<A>> DerefMut for VecImpl<T, A, M> {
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

impl<T: PartialEq, A: Release, B: Release, M: Mode<A>, N: Mode<B>> PartialEq<VecImpl<T, B, N>>
    for VecImpl<T, A, M>
{
    fn eq(&self, other: &VecImpl<T, B, N>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Eq, A: Release, M: Mode<A>> Eq for VecImpl<T, A, M> {}

impl<T: Hash, A: Release, M: Mode<A>> Hash for VecImpl<T, A, M> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl<T, A: Release, M: Mode<A>> Borrow<[T]> for VecImpl<T, A, M> {
    fn borrow(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, A: Release, M: Mode<A>> BorrowMut<[T]> for VecImpl<T, A, M> {
    fn borrow_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T, A: Release, M: Mode<A>> IntoIterator for VecImpl<T, A, M> {
    type Item = T;
    type IntoIter = IntoIter<T, A, M>;

    fn into_iter(self) -> Self::IntoIter {
        IntoIter::new(self.owner.into_remainder())
    }
}

impl<'a, T, A: Release, M: Mode<A>> IntoIterator for &'a VecImpl<T, A, M> {
    type Item = &'a T;
    type IntoIter = slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T, A: Release, M: Mode<A>> IntoIterator for &'a mut VecImpl<T, A, M> {
    type Item = &'a mut T;
    type IntoIter = slice::IterMut<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.as_mut_slice().iter_mut()
    }
}

impl<T, A: Release> VecImpl<T, A, Granted> {
    /// Sets a byte ceiling for this initial acquisition only. No implicit
    /// access beyond the request is taken by the ordinary vector.
    pub fn try_with_capacity_limit_in(
        capacity: usize,
        ceiling: usize,
        allocator: A,
    ) -> Result<Self, ReserveError> {
        let mut owner = PrefixImpl::new(allocator);
        owner.try_set_capacity_with_ceiling(capacity, ceiling)?;
        Ok(Self { owner })
    }
}
