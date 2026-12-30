//! Compact, fallible, allocator-aware contiguous sequences.
//! A nonempty backing allocation contains its length, unique receipt and elements.
//! The explicit allocator stays in the handle. No global allocator or FFI layout.
#![no_std]

mod storage;

#[cfg(feature = "serde")]
pub use serde_impl::ThinVecDeserializeSeed;

pub use allocx_core::{
    ExactOnly, MapBuildError, PushError, ReserveError,
    typed::{GrantPolicy, Growth, ReservePolicy},
};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicReport, Site};

#[cfg(feature = "serde")]
use serde::{Serialize, Serializer};

use core::{
    convert::Infallible,
    iter::FusedIterator,
    mem::size_of,
    ops::{Deref, DerefMut},
    ptr::{drop_in_place, slice_from_raw_parts_mut},
    slice::{Iter, IterMut, from_raw_parts, from_raw_parts_mut},
};

use allocx_core::{
    AllocRequest, AllocatorAware, CollectError, NewIn, Release, TryCloneIn, TryExtend,
    TryFromIterIn, TryMapIn, TryPush, TryReserve, TryWithCapacityIn,
};
use storage::Storage;

/// Owns an initialized prefix in its original allocation domain.
/// The handle's storage bookkeeping occupies one word; the supplied allocator
/// adds its own size and alignment. Option layout and the block header are not ABI.
///
/// ```compile_fail,E0502
/// use allocx_core::Release;
/// use allocx_thinvec::ThinVec;
/// fn blocked<A: Release>(v: &mut ThinVec<u8,A>) {
///     let prefix = v.as_slice();
///     let _ = v.try_push(1);
///     assert!(!prefix.is_empty());
/// }
/// ```
/// ```compile_fail,E0277
/// use allocx_core::Release;
/// use allocx_thinvec::ThinVec;
/// fn send<T:Send>() {}
/// fn needs_bound<A: Release>() { send::<ThinVec<u8,A>>(); }
/// ```
/// ```compile_fail,E0277
/// use allocx_core::Release;
/// use allocx_thinvec::ThinVec;
/// fn sync<T:Sync>() {}
/// fn needs_bound<A: Release>() { sync::<ThinVec<u8,A>>(); }
/// ```
/// ```compile_fail,E0521
/// use allocx_core::Release;
/// use allocx_thinvec::ThinVec;
/// fn needs_static<T:'static>(_: T) {}
/// fn cannot_escape(a: &dyn Release) { needs_static(ThinVec::<u8,_>::new_in(a)); }
/// ```
pub struct ThinVec<T, A: Release> {
    storage: Storage<T>,
    allocator: A,
}

/// Owning double-ended iterator. Dropping it retires remaining values and storage.
pub struct IntoIter<T, A: Release> {
    owner: ThinVec<T, A>,
    front: usize,
    back: usize,
}

// SAFETY: The whole allocation, including its sole receipt, values and issuing allocator, moves.
unsafe impl<T: Send, A: Release + Send> Send for ThinVec<T, A> {}

// SAFETY: Shared access exposes only shared values and allocator. No metadata writes through &self.
unsafe impl<T: Sync, A: Release + Sync> Sync for ThinVec<T, A> {}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Extend<T> for ThinVec<T, A> {
    #[track_caller]
    fn extend<I: IntoIterator<Item = T>>(&mut self, input: I) {
        let mut tail = input.into_iter();
        let result = TryExtend::try_extend(self, &mut tail).map_err(|error| error.panic_cause());
        if let Err(cause) = result {
            drop(tail);
            PanicReport::raise(PanicReport::new(
                const { Site::new("ThinVec::extend") },
                cause,
            ));
        }
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release + Default> FromIterator<T> for ThinVec<T, A> {
    #[track_caller]
    fn from_iter<I: IntoIterator<Item = T>>(input: I) -> Self {
        PanicReport::or_raise(
            <Self as TryFromIterIn>::try_from_iter(input),
            const { Site::new("ThinVec::from_iter") },
        )
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> ThinVec<T, A> {
    /// Like [`Self::try_with_capacity_in`], but panics if the requested capacity cannot be reserved.
    #[track_caller]
    pub fn with_capacity_in(capacity: usize, allocator: A) -> Self {
        PanicReport::or_raise(
            Self::try_with_capacity_in(capacity, allocator),
            const { Site::new("ThinVec::with_capacity_in") },
        )
    }

    /// Like [`Self::try_reserve`], but panics if growth fails.
    #[track_caller]
    pub fn reserve(&mut self, additional: usize) {
        PanicReport::or_raise(
            self.try_reserve(additional),
            const { Site::new("ThinVec::reserve") },
        );
    }

    /// Like [`Self::try_push`], but panics if growth fails.
    #[track_caller]
    pub fn push(&mut self, value: T) {
        PanicReport::or_raise(self.try_push(value), const { Site::new("ThinVec::push") });
    }
}

impl<T, A: Release> ThinVec<T, A> {
    /// Empty without allocating, including for an owning or dynamically dispatched handle.
    pub const fn new_in(allocator: A) -> Self {
        Self {
            storage: Storage::empty(),
            allocator,
        }
    }

    /// Reserves at least the stated element count; additional complete authorized slots are usable.
    pub fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_with_policy_in(capacity, allocator, ReservePolicy::known())
    }

    /// Applies growth and byte authorization to the whole combined allocation.
    pub fn try_with_capacity_with_policy_in(
        capacity: usize,
        allocator: A,
        policy: ReservePolicy,
    ) -> Result<Self, ReserveError> {
        let mut result = Self::new_in(allocator);
        result.try_reserve_with(capacity, policy)?;
        Ok(result)
    }

    /// Borrows the exact handle taken by the constructor.
    pub const fn allocator(&self) -> &A {
        &self.allocator
    }

    /// Initialized element count, not the number of reserved slots.
    #[inline]
    pub fn len(&self) -> usize {
        self.storage.len()
    }

    /// Whether there are no initialized elements (a backing allocation may remain).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Current positive exact request, including the header, or None if unallocated.
    pub fn allocation_request(&self) -> Option<AllocRequest> {
        self.storage.ticket().map(|t| t.request())
    }

    /// Exact whole-block byte count for repayment.
    pub fn requested_bytes(&self) -> usize {
        self.allocation_request().map_or(0, |r| r.layout().size())
    }

    /// Authorized whole-block byte count; the header is not a payload slot.
    pub fn granted_bytes(&self) -> usize {
        self.storage.ticket().map_or(0, |t| t.granted_len())
    }

    /// Number of slots requested in a real block (zero for ZSTs).
    pub fn requested_capacity(&self) -> usize {
        self.allocation_request()
            .map_or(0, |r| Storage::<T>::slots(r.layout().size()))
    }

    /// Number of complete usable slots; ZSTs have usize::MAX logical slots.
    #[inline]
    pub fn usable_capacity(&self) -> usize {
        Storage::<T>::slots(self.granted_bytes())
    }

    /// Remaining complete slots, not an initialized slice.
    pub fn spare_capacity(&self) -> usize {
        self.usable_capacity() - self.len()
    }

    /// Borrows just the initialized prefix.
    #[inline]
    pub fn as_slice(&self) -> &[T] {
        // SAFETY: len counts live, aligned, contiguous elements; data is aligned even for ZST/empty.
        unsafe { from_raw_parts(self.storage.data().as_ptr(), self.len()) }
    }

    /// Exclusively borrows just the initialized prefix.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: Same prefix, and the exclusive owner prevents mutation to its ticket or length.
        unsafe { from_raw_parts_mut(self.storage.data().as_ptr(), self.len()) }
    }

    /// Reserves additional slots with the ordinary geometric growth policy.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve_with(additional, ReservePolicy::grow())
    }

    /// Reserve relative to len. A sufficient existing grant is never reissued.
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
        let max = Storage::<T>::maximum();
        if required > max {
            return Err(ReserveError::CapacityOverflow);
        }
        let slots = policy
            .target::<T>(required, self.requested_capacity())?
            .min(max);
        self.resize(slots, policy.grant())
    }

    fn resize(&mut self, slots: usize, grant: GrantPolicy) -> Result<(), ReserveError> {
        if slots == 0 {
            // All values were already retired; the external guard retires this whole block.
            drop(self.storage.retire(&self.allocator));
        } else {
            let goal = grant.goal(Storage::<T>::request(slots)?)?;
            self.storage.resize(&self.allocator, goal)?;
        }
        Ok(())
    }

    /// Appends without allocating, returning the value unchanged if no complete slot is left.
    #[inline]
    pub fn try_push_reserved(&mut self, value: T) -> Result<(), T> {
        let len = self.len();
        if len == self.usable_capacity() {
            return Err(value);
        }
        // SAFETY: The next aligned slot is authorized but not live. Ownership transfers
        // before the length is published; writes at aligned dangling pointers for ZSTs are zero sized.
        unsafe {
            self.storage.data().as_ptr().add(len).write(value);
            self.storage.set_len(len + 1);
        }
        Ok(())
    }

    /// Appends one value, returning it and the capacity error on refusal.
    pub fn try_push(&mut self, value: T) -> Result<(), PushError<T>> {
        self.try_push_with(value, ReservePolicy::grow())
    }

    /// Uses the given policy only if a new allocation or renewal is really needed.
    pub fn try_push_with(&mut self, value: T, policy: ReservePolicy) -> Result<(), PushError<T>> {
        let value = match self.try_push_reserved(value) {
            Ok(()) => return Ok(()),
            Err(value) => value,
        };
        if let Err(error) = self.try_reserve_with(1, policy) {
            return Err(PushError::new(error, value));
        }
        self.commit_push(value);
        Ok(())
    }

    fn commit_push(&mut self, value: T) {
        assert!(
            self.try_push_reserved(value).is_ok(),
            "successful preflight reserved a complete slot"
        );
    }

    /// Removes the last value without reallocating.
    pub fn pop(&mut self) -> Option<T> {
        let index = self.len().checked_sub(1)?;
        // SAFETY: Revoke this live slot before moving the value out, including ZSTs with Drop.
        unsafe {
            self.storage.set_len(index);
            Some(self.storage.data().as_ptr().add(index).read())
        }
    }

    /// Removes the tail; the kept prefix stays valid if a destructor unwinds.
    pub fn truncate(&mut self, len: usize) {
        let old = self.len();
        if len >= old {
            return;
        }
        // SAFETY: Detach initialized suffix before invoking any user destructor.
        unsafe {
            self.storage.set_len(len);
            let start = self.storage.data().as_ptr().add(len);
            drop_in_place(slice_from_raw_parts_mut(start, old - len));
        }
    }

    /// Drops all values while retaining storage.
    pub fn clear(&mut self) {
        self.truncate(0);
    }

    /// May reduce the request but preserves the old grant as the new upper bound.
    pub fn try_shrink_request(&mut self) -> Result<(), ReserveError> {
        if self.len() >= self.requested_capacity() {
            return Ok(());
        }
        self.resize(
            self.len(),
            GrantPolicy::Bounded {
                max_bytes: self.granted_bytes(),
            },
        )
    }

    /// Makes the exact request and the authorization end at the last live element.
    /// This may increase the request when live elements use a previous grant.
    pub fn try_shrink_exact(&mut self) -> Result<(), ReserveError> {
        if size_of::<T>() == 0
            || self.storage.ticket().is_none()
            || (self.len() == self.requested_capacity()
                && self.requested_bytes() == self.granted_bytes())
        {
            return Ok(());
        }
        self.resize(self.len(), GrantPolicy::Exact)
    }

    /// Commits a prefix; failed item is recoverable and iterator is just past it.
    pub fn try_extend<I: Iterator<Item = T>>(&mut self, input: &mut I) -> Result<(), PushError<T>> {
        self.try_extend_with(input, ReservePolicy::grow())
    }

    /// Applies the same policy at *every* subsequent renewal, not only the first.
    pub fn try_extend_with<I: Iterator<Item = T>>(
        &mut self,
        input: &mut I,
        policy: ReservePolicy,
    ) -> Result<(), PushError<T>> {
        for value in input.by_ref() {
            self.try_push_with(value, policy)?;
        }
        Ok(())
    }

    /// Maps each logical item in order after reserving the destination using
    /// [`ReservePolicy::known`]. Unlike cloning, the element type may change.
    pub fn try_map_in<U, B, E, F>(
        &self,
        allocator: B,
        map: F,
    ) -> Result<ThinVec<U, B>, MapBuildError<E>>
    where
        B: Release,
        F: FnMut(&T) -> Result<U, E>,
    {
        TryMapIn::try_map_in(self, allocator, map)
    }

    /// Like [`Self::try_map_in`], with explicit growth and byte authorization.
    /// The policy covers the entire destination block, including the header.
    pub fn try_map_with_policy_in<U, B, E, F>(
        &self,
        allocator: B,
        policy: ReservePolicy,
        map: F,
    ) -> Result<ThinVec<U, B>, MapBuildError<E>>
    where
        B: Release,
        F: FnMut(&T) -> Result<U, E>,
    {
        TryMapIn::try_map_with_policy_in(self, allocator, policy, map)
    }

    /// Copies the initialized elements to an independently selected endpoint.
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<ThinVec<T, B>, ReserveError>
    where
        T: Clone,
    {
        self.try_map_with_policy_in(allocator, ReservePolicy::known(), |value| {
            Ok::<_, Infallible>(value.clone())
        })
        .map_err(|error| match error {
            MapBuildError::Reserve(error) => error,
            MapBuildError::Element { cause, .. } => match cause {},
        })
    }
}

impl<T, A: Release> Drop for ThinVec<T, A> {
    fn drop(&mut self) {
        let len = self.len();
        let data = self.storage.data();
        let _guard = self.storage.retire(&self.allocator);
        // SAFETY: Values are still physically present. A single independent guard
        // releases the exact ticket after the last drop, including during unwind.
        unsafe { drop_in_place(slice_from_raw_parts_mut(data.as_ptr(), len)) };
    }
}

impl<T, A: Release> Deref for ThinVec<T, A> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, A: Release> DerefMut for ThinVec<T, A> {
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T, A: Release> AllocatorAware for ThinVec<T, A> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<T, A: Release> NewIn for ThinVec<T, A> {
    fn new_in(allocator: A) -> Self {
        Self::new_in(allocator)
    }
}

impl<T, A: Release> TryWithCapacityIn for ThinVec<T, A> {
    fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_in(capacity, allocator)
    }
}

impl<T, A: Release> TryReserve for ThinVec<T, A> {
    fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve(additional)
    }
}

impl<T, A: Release> TryPush<T> for ThinVec<T, A> {
    fn try_push(&mut self, v: T) -> Result<(), PushError<T>> {
        self.try_push(v)
    }
}

impl<T, A: Release> TryExtend<T> for ThinVec<T, A> {
    fn try_extend<I: Iterator<Item = T>>(&mut self, i: &mut I) -> Result<(), PushError<T>> {
        self.try_extend(i)
    }
}

impl<T, A: Release> TryFromIterIn for ThinVec<T, A> {
    type Item = T;
    type Error<I: Iterator<Item = T>> = CollectError<Self, Option<T>, I>;

    fn try_from_iter_in<I: IntoIterator<Item = T>>(
        input: I,
        allocator: A,
    ) -> Result<Self, Self::Error<I::IntoIter>> {
        let mut iter = input.into_iter();
        let mut output = Self::new_in(allocator);
        if let Err(e) = output.try_reserve_with(iter.size_hint().0, ReservePolicy::known()) {
            return Err(CollectError::new(e, output, None, iter));
        }
        match output.try_extend(&mut iter) {
            Ok(()) => Ok(output),
            Err(e) => Err(CollectError::new(
                e.error(),
                output,
                Some(e.into_value()),
                iter,
            )),
        }
    }
}

impl<T, A: Release> TryMapIn for ThinVec<T, A> {
    type Item = T;
    type Mapped<U, B: Release> = ThinVec<U, B>;

    fn try_map_with_policy_in<U, B, E, F>(
        &self,
        allocator: B,
        policy: ReservePolicy,
        mut map: F,
    ) -> Result<Self::Mapped<U, B>, MapBuildError<E>>
    where
        B: Release,
        F: FnMut(&T) -> Result<U, E>,
    {
        let mut mapped = ThinVec::try_with_capacity_with_policy_in(self.len(), allocator, policy)
            .map_err(MapBuildError::Reserve)?;
        for (index, value) in self.iter().enumerate() {
            let value = map(value).map_err(|cause| MapBuildError::Element { index, cause })?;
            mapped.commit_push(value);
        }
        Ok(mapped)
    }
}

impl<T: Clone, A: Release> TryCloneIn for ThinVec<T, A> {
    type Cloned<B: Release> = ThinVec<T, B>;

    fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Self::Cloned<B>, ReserveError> {
        self.try_clone_in(allocator)
    }
}

impl<'a, T, A: Release> IntoIterator for &'a ThinVec<T, A> {
    type Item = &'a T;
    type IntoIter = Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<'a, T, A: Release> IntoIterator for &'a mut ThinVec<T, A> {
    type Item = &'a mut T;
    type IntoIter = IterMut<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.as_mut_slice().iter_mut()
    }
}

impl<T, A: Release> IntoIterator for ThinVec<T, A> {
    type Item = T;
    type IntoIter = IntoIter<T, A>;

    fn into_iter(mut self) -> Self::IntoIter {
        let back = self.len();
        // SAFETY: All live elements are now owned by the iterator range instead of self.
        unsafe {
            self.storage.set_len(0);
        }
        IntoIter {
            owner: self,
            front: 0,
            back,
        }
    }
}

impl<T, A: Release> Iterator for IntoIter<T, A> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        if self.front == self.back {
            return None;
        }
        let index = self.front;
        self.front += 1;
        // SAFETY: range was live; move ownership only after excluding it from that range.
        Some(unsafe { self.owner.storage.data().as_ptr().add(index).read() })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.back - self.front;
        (n, Some(n))
    }
}

impl<T, A: Release> DoubleEndedIterator for IntoIter<T, A> {
    fn next_back(&mut self) -> Option<T> {
        if self.front == self.back {
            return None;
        }
        self.back -= 1;
        // SAFETY: The removed index was initialized and is no longer in the live range.
        Some(unsafe { self.owner.storage.data().as_ptr().add(self.back).read() })
    }
}

impl<T, A: Release> ExactSizeIterator for IntoIter<T, A> {}

impl<T, A: Release> FusedIterator for IntoIter<T, A> {}

impl<T, A: Release> Drop for IntoIter<T, A> {
    fn drop(&mut self) {
        let first = self.front;
        self.front = self.back;
        // SAFETY: This is exactly the unread subrange. Field drop retires the
        // block even if element destruction unwinds; owner itself has len zero.
        unsafe {
            let data = self.owner.storage.data().as_ptr().add(first);
            drop_in_place(slice_from_raw_parts_mut(data, self.back - first));
        }
    }
}

#[cfg(feature = "serde")]
impl<T: Serialize, A: Release> Serialize for ThinVec<T, A> {
    fn serialize<Out: Serializer>(&self, s: Out) -> Result<Out::Ok, Out::Error> {
        self.as_slice().serialize(s)
    }
}

#[cfg(feature = "serde")]
mod serde_impl {
    //! Only logical values are serialized. Seeds select resources and never reserve from a size hint.
    use crate::ThinVec;
    use allocx_core::Release;
    use core::{
        fmt::{self, Formatter},
        marker::PhantomData,
    };
    use serde::{
        Deserialize, Deserializer,
        de::{DeserializeSeed, Error, SeqAccess, Visitor},
    };

    // At the caller's bound, test for sequence termination without decoding an extra payload.
    struct Excess;

    impl<'de> Deserialize<'de> for Excess {
        fn deserialize<D: Deserializer<'de>>(_: D) -> Result<Self, D::Error> {
            Err(D::Error::custom("input item limit exceeded"))
        }
    }

    /// Decodes a sequence of elements, using caller-selected resources.
    pub struct ThinVecDeserializeSeed<T, A> {
        allocator: A,
        max_items: usize,
        marker: PhantomData<fn(T)>,
    }

    impl<T, A> ThinVecDeserializeSeed<T, A> {
        /// Selects the allocator for the result. Nothing is allocated yet.
        pub const fn new(allocator: A) -> Self {
            Self {
                allocator,
                max_items: usize::MAX,
                marker: PhantomData,
            }
        }

        /// Caps the number of input items, including duplicates. Does not cap resources used by user payloads.
        pub const fn with_item_limit(mut self, max_items: usize) -> Self {
            self.max_items = max_items;
            self
        }
    }

    impl<'de, T: Deserialize<'de>, A: Release> DeserializeSeed<'de> for ThinVecDeserializeSeed<T, A> {
        type Value = ThinVec<T, A>;

        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            d.deserialize_seq(self)
        }
    }

    impl<'de, T: Deserialize<'de>, A: Release> Visitor<'de> for ThinVecDeserializeSeed<T, A> {
        type Value = ThinVec<T, A>;

        fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
            f.write_str("a sequence of elements")
        }

        fn visit_seq<I: SeqAccess<'de>>(self, mut input: I) -> Result<Self::Value, I::Error> {
            let mut out = ThinVec::new_in(self.allocator);
            for _ in 0..self.max_items {
                let Some(value) = input.next_element::<T>()? else {
                    return Ok(out);
                };
                out.try_push(value)
                    .map_err(|e| I::Error::custom(e.error()))?;
            }
            input.next_element::<Excess>()?;
            Ok(out)
        }
    }
}
