//! A fallible contiguous vector backed by an explicitly supplied allocator.
//! The crate is `no_std` and does not select a global or default allocator.
//! `Vec` dereferences to its initialized slice; iterator construction and cloning stay fallible.
//! The optional `serde` feature adds sequence serialization and allocator-aware deserialization.
#![no_std]
#![forbid(unsafe_code)]

mod range;

pub use allocx_core::{
    ExactOnly, InsertError, InsertErrorKind, MapBuildError, PushError,
    typed::{GrantPolicy, Growth, ReservePolicy},
};
pub use range::{Drain, ExchangeError, ExchangeSide, IntoIter, RangeError};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicCause, PanicReport, Site};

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
    TryMapIn, TryPush, TryReserve, TryWithCapacityIn, typed::Prefix,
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

/// A single contiguous initialized prefix. Capacity comes from the current authorization,
/// not from allocator slack; the original request remains the sole layout for repayment.
/// Geometric growth and permitted excess can be selected independently on each issuance.
pub struct Vec<T, A: Release> {
    owner: Prefix<T, A>,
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

impl<T, A: Release> TryMapIn for Vec<T, A> {
    type Item = T;
    type Mapped<U, B: Release> = Vec<U, B>;

    fn try_map_with_policy_in<U, B, E, F>(
        &self,
        allocator: B,
        policy: ReservePolicy,
        map: F,
    ) -> Result<Self::Mapped<U, B>, MapBuildError<E>>
    where
        B: Release,
        F: FnMut(&Self::Item) -> Result<U, E>,
    {
        Vec::map_slice_with(self.as_slice(), allocator, policy, map)
    }
}

impl<T: Clone, A: Release> TryCloneIn for Vec<T, A> {
    type Cloned<B: Release> = Vec<T, B>;

    fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Self::Cloned<B>, ReserveError> {
        Vec::clone_slice_in(self.as_slice(), allocator, ReservePolicy::known())
    }
}

impl<T: Clone, A: Release + Clone> TryClone for Vec<T, A> {
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        Self::clone_slice_in(
            self.as_slice(),
            self.allocator().clone(),
            ReservePolicy::known(),
        )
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
    #[track_caller]
    fn from_iter<I: IntoIterator<Item = T>>(input: I) -> Self {
        PanicReport::or_raise(
            <Self as TryFromIterIn>::try_from_iter(input),
            const { Site::new("Vec::from_iter") },
        )
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Extend<T> for Vec<T, A> {
    #[track_caller]
    fn extend<I: IntoIterator<Item = T>>(&mut self, input: I) {
        let mut tail = input.into_iter();
        let result = TryExtend::try_extend(self, &mut tail).map_err(|error| error.panic_cause());
        if let Err(cause) = result {
            drop(tail);
            PanicReport::raise(PanicReport::new(const { Site::new("Vec::extend") }, cause));
        }
    }
}

impl<'a, T: Clone, A: Release + ?Sized> TryFromBorrowedIn<[T], &'a A> for Vec<T, &'a A> {
    fn try_from_borrowed_in(value: &[T], allocator: &'a A) -> Result<Self, BuildInError<&'a A>> {
        Self::clone_slice_in(value, allocator, ReservePolicy::known())
            .map_err(|error| BuildInError::new(error, allocator))
    }
}

// Checked positions and successful preflight guarantee the owner can commit.
// A rejected commit is a library bug, never a recoverable reservation error.
#[inline]
fn require_reserved(committed: bool) {
    assert!(committed, "invalid reserved vector operation");
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Vec<T, A> {
    /// Like [`Self::try_with_capacity_in`], but panics if the requested capacity cannot be reserved.
    #[track_caller]
    pub fn with_capacity_in(capacity: usize, allocator: A) -> Self {
        PanicReport::or_raise(
            Self::try_with_capacity_in(capacity, allocator),
            const { Site::new("Vec::with_capacity_in") },
        )
    }

    /// Like [`Self::try_reserve`], but panics if growth fails.
    #[track_caller]
    pub fn reserve(&mut self, additional: usize) {
        PanicReport::or_raise(
            self.try_reserve(additional),
            const { Site::new("Vec::reserve") },
        );
    }

    /// Like [`Self::try_extend_from_slice`], but panics if the slice cannot be appended.
    #[track_caller]
    pub fn extend_from_slice(&mut self, values: &[T])
    where
        T: Copy,
    {
        PanicReport::or_raise(
            self.try_extend_from_slice(values),
            const { Site::new("Vec::extend_from_slice") },
        );
    }

    /// Like [`Self::try_shrink_request`], but panics if lowering the requested capacity fails.
    /// The allocator may still authorize capacity beyond the request.
    #[track_caller]
    pub fn shrink_request(&mut self) {
        PanicReport::or_raise(
            self.try_shrink_request(),
            const { Site::new("Vec::shrink_request") },
        );
    }

    /// Like [`Self::try_shrink_exact`], but panics if issuing the precise live capacity fails.
    /// If live values occupy authorized excess, the exact request may grow.
    #[track_caller]
    pub fn shrink_exact(&mut self) {
        PanicReport::or_raise(
            self.try_shrink_exact(),
            const { Site::new("Vec::shrink_exact") },
        );
    }
}

impl<T, A: Release> Vec<T, A> {
    /// Creates an empty collection without requesting storage.
    pub fn new_in(allocator: A) -> Self {
        Self {
            owner: Prefix::new(allocator),
        }
    }

    /// Creates an empty collection with at least `capacity` element slots.
    pub fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        let owner = Prefix::try_with_grant(capacity, allocator, GrantPolicy::AllowExcess)?;
        Ok(Self { owner })
    }

    /// Constructs an empty vector using only this issuance's growth and grant preferences.
    pub fn try_with_capacity_with_policy_in(
        capacity: usize,
        allocator: A,
        policy: ReservePolicy,
    ) -> Result<Self, ReserveError> {
        let target = policy.target::<T>(capacity, 0)?;
        let owner = Prefix::try_with_grant(target, allocator, policy.grant())?;
        Ok(Self { owner })
    }

    /// Transfers the complete endpoint, generation and initialized prefix together.
    pub fn into_prefix(self) -> Prefix<T, A> {
        self.owner
    }

    /// Takes ownership without reconstructing a ticket from a pointer or length.
    pub fn from_prefix(owner: Prefix<T, A>) -> Self {
        Self { owner }
    }

    /// Opts into persistent exact issuance without dropping access already granted.
    /// A record with any excess returns the original vector unchanged.
    pub fn try_into_exact_only(self) -> Result<Vec<T, ExactOnly<A>>, Self> {
        match self.owner.try_into_exact_only() {
            Ok(owner) => Ok(Vec::from_prefix(owner)),
            Err(owner) => Err(Self::from_prefix(owner)),
        }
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
        self.owner.len()
    }

    /// Complete usable slots, or usize::MAX logical slots when T is zero-sized.
    pub const fn usable_capacity(&self) -> usize {
        self.owner.usable_capacity()
    }

    /// Authorized whole slots beyond the initialized prefix, not a byte or initialization count.
    pub const fn spare_capacity(&self) -> usize {
        self.owner.spare_capacity()
    }

    /// Current request including alignment; absent for unallocated storage and ZSTs.
    pub const fn allocation_request(&self) -> Option<AllocRequest> {
        self.owner.allocation_request()
    }

    /// Byte length of the original request used for release and request accounting.
    pub const fn requested_bytes(&self) -> usize {
        self.owner.requested_bytes()
    }

    /// Element count in the actual request; zero for unallocated storage and ZSTs.
    pub const fn requested_capacity(&self) -> usize {
        self.owner.requested_capacity()
    }

    /// Accessible bytes including any partial final element. Not all are initialized.
    pub const fn granted_bytes(&self) -> usize {
        self.owner.granted_bytes()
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
        self.try_reserve_with(additional, ReservePolicy::grow())
    }

    /// Reserves space for this operation. Existing authority is never revoked by a no-op.
    /// Growth is based on the requested count, even if initialized values exceed that count.
    /// A selected layout that exceeds a bounded ceiling is refused without invoking the endpoint.
    #[inline]
    pub fn try_reserve_with(
        &mut self,
        additional: usize,
        policy: ReservePolicy,
    ) -> Result<(), ReserveError> {
        let required = self
            .len()
            .checked_add(additional)
            .ok_or(ReserveError::CapacityOverflow)?;
        if required <= self.usable_capacity() {
            return Ok(());
        }
        let target = policy.target::<T>(required, self.requested_capacity())?;
        self.owner.try_set_capacity_with(target, policy.grant())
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

    /// Commits a value only to an already authorized slot. Returns it without any issuance
    /// when full, including at the logical ZST length limit.
    #[inline]
    pub fn try_push_reserved(&mut self, value: T) -> Result<(), T> {
        self.owner.try_push_reserved(value)
    }

    /// Appends a copied slice after reserving once, leaving the vector unchanged on failure.
    pub fn try_extend_from_slice(&mut self, values: &[T]) -> Result<(), ReserveError>
    where
        T: Copy,
    {
        self.try_extend_from_slice_with(values, ReservePolicy::grow())
    }

    /// Reserves once with the selected issuance policy before copying the complete slice.
    pub fn try_extend_from_slice_with(
        &mut self,
        values: &[T],
        policy: ReservePolicy,
    ) -> Result<(), ReserveError>
    where
        T: Copy,
    {
        self.try_reserve_with(values.len(), policy)?;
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
        self.try_insert_from_slice_with(index, values, ReservePolicy::grow())
    }

    /// Validates the index and reserves the full copied insertion before moving any value.
    pub fn try_insert_from_slice_with(
        &mut self,
        index: usize,
        values: &[T],
        policy: ReservePolicy,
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
        self.try_reserve_with(values.len(), policy)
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
    pub fn try_drain(&mut self, range: Range<usize>) -> Result<Drain<'_, T, A>, RangeError> {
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
    #[track_caller]
    pub fn drain(&mut self, range: Range<usize>) -> Drain<'_, T, A> {
        match self.try_drain(range) {
            Ok(drain) => drain,
            Err(RangeError::InvalidBounds) => PanicReport::raise(PanicReport::new(
                const { Site::new("Vec::drain") },
                PanicCause::invalid_bounds(),
            )),
        }
    }

    /// Immediately exchanges a half-open range with the entire contents of `exchange`.
    ///
    /// On success, `exchange` contains the removed values in their original order.
    /// Only the growing side may allocate; on error both vectors are unchanged.
    /// Elements move between domains, but each buffer stays with its own allocator.
    pub fn try_exchange_range<B: Release>(
        &mut self,
        range: Range<usize>,
        exchange: &mut Vec<T, B>,
    ) -> Result<(), ExchangeError> {
        self.try_exchange_range_with(range, exchange, ReservePolicy::grow())
    }

    /// As [Self::try_exchange_range], selecting the issuance policy for the only side that may grow.
    pub fn try_exchange_range_with<B: Release>(
        &mut self,
        range: Range<usize>,
        exchange: &mut Vec<T, B>,
        policy: ReservePolicy,
    ) -> Result<(), ExchangeError> {
        let removed = RangeError::checked_len(&range, self.len()).map_err(ExchangeError::Range)?;
        let added = exchange.len();
        if added > removed {
            self.try_reserve_with(added - removed, policy)
                .map_err(|cause| ExchangeError::Reserve {
                    side: ExchangeSide::Destination,
                    cause,
                })?;
        } else if removed > added {
            exchange
                .try_reserve_with(removed - added, policy)
                .map_err(|cause| ExchangeError::Reserve {
                    side: ExchangeSide::Exchange,
                    cause,
                })?;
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

    /// Lowers the requested layout when all live values fit a smaller request. The old byte
    /// authorization caps the new one; the endpoint need not reduce its actual grant.
    pub fn try_shrink_request(&mut self) -> Result<(), ReserveError> {
        if self.len() >= self.requested_capacity() {
            return Ok(());
        }
        self.owner.try_set_capacity_with(
            self.len(),
            GrantPolicy::Bounded {
                max_bytes: self.granted_bytes(),
            },
        )
    }

    /// Reissues exactly the initialized prefix with no authorized tail. This may **increase**
    /// the requested bytes when the prefix occupies previously granted excess. Failure is atomic.
    pub fn try_shrink_exact(&mut self) -> Result<(), ReserveError> {
        // A live prefix fits the grant (at most isize::MAX); ZSTs have zero bytes.
        let bytes = self.len() * size_of::<T>();
        if self.requested_bytes() == bytes && self.granted_bytes() == bytes {
            return Ok(());
        }
        self.owner.try_set_capacity(self.len())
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

    /// Plans a fresh destination from the source length, never its request or grant.
    pub fn try_clone_with_policy_in<B: Release>(
        &self,
        allocator: B,
        policy: ReservePolicy,
    ) -> Result<Vec<T, B>, ReserveError>
    where
        T: Clone,
    {
        Vec::clone_slice_in(self.as_slice(), allocator, policy)
    }

    /// Maps each element freshly into the destination domain, using the known-length policy.
    pub fn try_map_in<U, B, E, F>(
        &self,
        allocator: B,
        map: F,
    ) -> Result<Vec<U, B>, MapBuildError<E>>
    where
        B: Release,
        F: FnMut(&T) -> Result<U, E>,
    {
        <Self as TryMapIn>::try_map_in(self, allocator, map)
    }

    /// Maps in logical order with an explicit reservation policy. The full destination
    /// reservation precedes any callbacks; see [`TryMapIn`] for recovery semantics.
    pub fn try_map_with_policy_in<U, B, E, F>(
        &self,
        allocator: B,
        policy: ReservePolicy,
        map: F,
    ) -> Result<Vec<U, B>, MapBuildError<E>>
    where
        B: Release,
        F: FnMut(&T) -> Result<U, E>,
    {
        <Self as TryMapIn>::try_map_with_policy_in(self, allocator, policy, map)
    }

    fn clone_slice_in(
        source: &[T],
        allocator: A,
        policy: ReservePolicy,
    ) -> Result<Self, ReserveError>
    where
        T: Clone,
    {
        Self::map_slice_with(source, allocator, policy, |value| {
            Ok::<T, Infallible>(value.clone())
        })
        .map_err(|error| match error {
            MapBuildError::Reserve(error) => error,
            MapBuildError::Element { cause, .. } => match cause {},
        })
    }

    fn map_slice_with<S, E, F>(
        source: &[S],
        allocator: A,
        policy: ReservePolicy,
        mut map: F,
    ) -> Result<Self, MapBuildError<E>>
    where
        F: FnMut(&S) -> Result<T, E>,
    {
        let mut mapped = Self::try_with_capacity_with_policy_in(source.len(), allocator, policy)
            .map_err(MapBuildError::Reserve)?;
        for (index, value) in source.iter().enumerate() {
            let value = map(value).map_err(|cause| MapBuildError::Element { index, cause })?;
            mapped.commit_mapped(value);
        }
        Ok(mapped)
    }

    fn commit_mapped(&mut self, value: T) {
        assert!(
            self.owner.try_push_reserved(value).is_ok(),
            "allocx: reserved mapping capacity exhausted"
        );
    }

    /// Returns an iterator over shared references to initialized elements.
    pub fn iter(&self) -> slice::Iter<'_, T> {
        self.as_slice().iter()
    }

    /// Appends an element and panics if the fallible operation cannot reserve storage.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn push(&mut self, value: T) {
        PanicReport::or_raise(self.try_push(value), const { Site::new("Vec::push") });
    }

    /// Inserts an element and panics if the index is invalid or storage cannot be reserved.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn insert(&mut self, index: usize, value: T) {
        PanicReport::or_raise(
            self.try_insert(index, value),
            const { Site::new("Vec::insert") },
        );
    }
}

impl<T, A: Release> Vec<T, ExactOnly<A>> {
    /// Removes the persistent cap without an allocation or change to the live record.
    pub fn into_unrestricted(self) -> Vec<T, A> {
        Vec::from_prefix(self.owner.into_unrestricted())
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

impl<T, A: Release> IntoIterator for Vec<T, A> {
    type Item = T;
    type IntoIter = IntoIter<T, A>;

    fn into_iter(self) -> Self::IntoIter {
        IntoIter::new(self.owner.into_remainder())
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

/// The caller has successfully reserved at least one slot for this element.
#[doc(hidden)]
#[inline]
pub fn push_literal<T, A: Release>(output: &mut Vec<T, A>, value: T) {
    assert!(
        output.try_push_reserved(value).is_ok(),
        "reserved vector literal exceeded its length"
    );
}

/// Builds a repeated vector; only clones after a successful reservation.
#[doc(hidden)]
pub fn repeat_literal<T: Clone, A: Release>(
    allocator: A,
    value: T,
    n: usize,
) -> Result<Vec<T, A>, ReserveError> {
    let mut output = Vec::try_with_capacity_in(n, allocator)?;
    if n != 0 {
        for _ in 1..n {
            push_literal(&mut output, value.clone());
        }
        push_literal(&mut output, value);
    }
    Ok(output)
}

/// Builds a vector in the indicated domain, returning a reservation error on failure.
///
/// `try_vec![in a; x, y]` evaluates the allocator once and reserves space for
/// the entire list **before** evaluating any element. Successful elements are
/// then evaluated left to right. `try_vec![in a; value; n]` evaluates those
/// three inputs once, in that order; it clones at most `n - 1` times and moves
/// the original last. At zero, the original is still evaluated and dropped.
/// Omit `in a;` only when the result type identifies a default allocator.
#[macro_export]
macro_rules! try_vec {
    (@unit $ignored:expr) => { () };
    (in $allocator:expr; $value:expr; $count:expr) => {
        $crate::repeat_literal($allocator, $value, $count)
    };
    (in $allocator:expr; $($item:expr),+ $(,)?) => {{
        let n = [$($crate::try_vec!(@unit $item)),+].len();
        match $crate::Vec::try_with_capacity_in(n, $allocator) {
            $crate::__literal::Result::Ok(mut output) => {
                $($crate::push_literal(&mut output, $item);)+
                $crate::__literal::Result::Ok(output)
            }
            $crate::__literal::Result::Err(error) => $crate::__literal::Result::Err(error),
        }
    }};
    (in $allocator:expr;) => { $crate::Vec::try_with_capacity_in(0, $allocator) };
    () => { $crate::try_vec![in $crate::__literal::Default::default();] };
    ($value:expr; $count:expr) => { $crate::try_vec![in $crate::__literal::Default::default(); $value; $count] };
    ($($item:expr),+ $(,)?) => { $crate::try_vec![in $crate::__literal::Default::default(); $($item),+] };
}

/// Completes the allocator-aware literal without imposing bounds on its elements.
#[doc(hidden)]
#[cfg(feature = "panic-api")]
#[track_caller]
pub fn finish_literal<T, A: Release>(result: Result<Vec<T, A>, ReserveError>) -> Vec<T, A> {
    PanicReport::or_raise(result, const { Site::new("vec!") })
}

/// Panic-on-reservation-failure counterpart of [`try_vec!`]; same evaluation order.
#[cfg(feature = "panic-api")]
#[macro_export]
macro_rules! vec {
    ($($items:tt)*) => { $crate::finish_literal($crate::try_vec![$($items)*]) };
}

#[doc(hidden)]
pub mod __literal {
    pub use core::{default::Default, result::Result};
}
