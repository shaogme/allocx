#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicReport, Site};

#[cfg(feature = "serde")]
use serde::{Serialize, Serializer, ser::SerializeSeq};

use core::{
    convert::Infallible,
    iter::FusedIterator,
    marker::PhantomData,
    mem::{MaybeUninit, forget, size_of},
    ptr::{NonNull, copy, copy_nonoverlapping, read},
    slice,
};

use allocx_core::{
    AllocRequest, AllocatorAware, CollectError, InsertError, InsertErrorKind, MapBuildError, NewIn,
    PushError, RawBuffer, Release, ReserveError, TryClone, TryCloneIn, TryExtend, TryFromIterIn,
    TryInsertAt, TryMapIn, TryPushBack, TryPushFront, TryReserve, TryWithCapacityIn,
    typed::ReservePolicy,
};

#[cfg(test)]
use {
    allocx_core::typed::{GrantPolicy, Growth},
    allocx_testkit::{InspectStatsExt, ModelAllocator, ModelConfig, TracingAllocator},
    std::{
        cell::Cell,
        collections::VecDeque as StdDeque,
        sync::atomic::{AtomicUsize, Ordering},
        vec::Vec,
    },
};

/// A double-ended sequence stored in a circular allocation.
pub struct VecDeque<T, A: Release> {
    buffer: RawBuffer<T, A>,
    head: usize,
    len: usize,
}

/// A partial VecDeque, the rejected element, and the iterator after that element.
pub type VecDequeTryFromIterError<T, A, I> = CollectError<VecDeque<T, A>, T, I>;

/// Consumes a VecDeque from either end. It keeps the original allocator
/// and drops the remaining elements when iteration ends early.
pub struct IntoIter<T, A: Release> {
    inner: VecDeque<T, A>,
}

impl<T, A: Release> AllocatorAware for VecDeque<T, A> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<T, A: Release> TryMapIn for VecDeque<T, A> {
    type Item = T;
    type Mapped<U, B: Release> = VecDeque<U, B>;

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
        let mut mapped = VecDeque::try_with_capacity_with_policy_in(self.len(), allocator, policy)
            .map_err(MapBuildError::Reserve)?;
        for (index, value) in self.iter().enumerate() {
            let value = map(value).map_err(|cause| MapBuildError::Element { index, cause })?;
            mapped.commit_back(value);
        }
        Ok(mapped)
    }
}

impl<T: Clone, A: Release> TryCloneIn for VecDeque<T, A> {
    type Cloned<B: Release> = VecDeque<T, B>;

    fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Self::Cloned<B>, ReserveError> {
        self.clone_storage_in(allocator)
    }
}

impl<T: Clone, A: Release + Clone> TryClone for VecDeque<T, A> {
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        <Self as TryCloneIn>::try_clone_in(self, self.allocator().clone())
    }
}

impl<T, A: Release> NewIn for VecDeque<T, A> {
    fn new_in(allocator: A) -> Self {
        Self::new_in(allocator)
    }
}

impl<T, A: Release> TryWithCapacityIn for VecDeque<T, A> {
    fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_in(capacity, allocator)
    }
}

impl<T, A: Release> TryReserve for VecDeque<T, A> {
    fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve(additional)
    }
}

impl<T, A: Release> TryInsertAt<T> for VecDeque<T, A> {
    fn try_insert_at(&mut self, index: usize, value: T) -> Result<(), InsertError<T>> {
        self.try_insert(index, value)
    }
}

impl<T, A: Release> TryPushBack<T> for VecDeque<T, A> {
    fn try_push_back(&mut self, value: T) -> Result<(), PushError<T>> {
        self.try_push_back(value)
    }
}

impl<T, A: Release> TryPushFront<T> for VecDeque<T, A> {
    fn try_push_front(&mut self, value: T) -> Result<(), PushError<T>> {
        self.try_push_front(value)
    }
}

impl<T, A: Release> TryExtend<T> for VecDeque<T, A> {
    fn try_extend<I: Iterator<Item = T>>(&mut self, input: &mut I) -> Result<(), PushError<T>> {
        VecDeque::try_extend(self, input)
    }
}

impl<T, A: Release> TryFromIterIn for VecDeque<T, A> {
    type Item = T;
    type Error<I: Iterator<Item = T>> = VecDequeTryFromIterError<T, A, I>;

    fn try_from_iter_in<I: IntoIterator<Item = T>>(
        input: I,
        allocator: A,
    ) -> Result<Self, Self::Error<I::IntoIter>> {
        let mut partial = Self::new_in(allocator);
        let mut remaining = input.into_iter();
        if let Err(error) = partial.try_extend(&mut remaining) {
            return Err(CollectError::new(
                error.error(),
                partial,
                error.into_value(),
                remaining,
            ));
        }
        Ok(partial)
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release + Default> FromIterator<T> for VecDeque<T, A> {
    #[track_caller]
    fn from_iter<I: IntoIterator<Item = T>>(input: I) -> Self {
        PanicReport::or_raise(
            <Self as TryFromIterIn>::try_from_iter(input),
            const { Site::new("VecDeque::from_iter") },
        )
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Extend<T> for VecDeque<T, A> {
    #[track_caller]
    fn extend<I: IntoIterator<Item = T>>(&mut self, input: I) {
        let mut tail = input.into_iter();
        let result = TryExtend::try_extend(self, &mut tail).map_err(|error| error.panic_cause());
        if let Err(cause) = result {
            drop(tail);
            PanicReport::raise(PanicReport::new(
                const { Site::new("VecDeque::extend") },
                cause,
            ));
        }
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> VecDeque<T, A> {
    /// Like [`Self::try_with_capacity_in`], but panics if the requested capacity cannot be reserved.
    #[track_caller]
    pub fn with_capacity_in(capacity: usize, allocator: A) -> Self {
        PanicReport::or_raise(
            Self::try_with_capacity_in(capacity, allocator),
            const { Site::new("VecDeque::with_capacity_in") },
        )
    }

    /// Like [`Self::try_reserve`], but panics if growth fails.
    #[track_caller]
    pub fn reserve(&mut self, additional: usize) {
        PanicReport::or_raise(
            self.try_reserve(additional),
            const { Site::new("VecDeque::reserve") },
        );
    }

    /// Like [`Self::try_insert`], but panics if the index exceeds the length or reservation fails.
    #[track_caller]
    pub fn insert(&mut self, index: usize, value: T) {
        PanicReport::or_raise(
            self.try_insert(index, value),
            const { Site::new("VecDeque::insert") },
        );
    }
}

impl<T, A: Release> VecDeque<T, A> {
    /// Builds one item at a time, without reserving the iterator's size hint.
    /// Failure returns the committed prefix, rejected item and unconsumed tail.
    pub fn try_from_iter_in<I: IntoIterator<Item = T>>(
        input: I,
        allocator: A,
    ) -> Result<Self, VecDequeTryFromIterError<T, A, I::IntoIter>> {
        <Self as TryFromIterIn>::try_from_iter_in(input, allocator)
    }

    /// Appends each item at the back, stopping at the first failure.
    /// The prefix remains committed; `input` is just past the returned item.
    pub fn try_extend<I: Iterator<Item = T>>(&mut self, input: &mut I) -> Result<(), PushError<T>> {
        self.try_extend_with(input, ReservePolicy::grow_exact())
    }

    /// Appends in input order with this policy. Each accepted item is committed; on refusal
    /// `input` is just past the returned item.
    pub fn try_extend_with<I: Iterator<Item = T>>(
        &mut self,
        input: &mut I,
        policy: ReservePolicy,
    ) -> Result<(), PushError<T>> {
        for item in input {
            self.try_push_back_with(item, policy)?;
        }
        Ok(())
    }

    /// Appends a whole Copy slice at the back, growing geometrically with exact authorization.
    pub fn try_extend_from_slice(&mut self, values: &[T]) -> Result<(), ReserveError>
    where
        T: Copy,
    {
        self.try_extend_from_slice_with(values, ReservePolicy::grow_exact())
    }

    /// Reserves once before copying the entire slice. A refusal leaves the ring untouched;
    /// appending inside the current grant does not change the head or move existing values.
    pub fn try_extend_from_slice_with(
        &mut self,
        values: &[T],
        policy: ReservePolicy,
    ) -> Result<(), ReserveError>
    where
        T: Copy,
    {
        self.try_reserve_with(values.len(), policy)?;
        if !values.is_empty() && size_of::<T>() != 0 {
            let capacity = self.usable_capacity();
            let tail = slot_for(self.head, capacity, self.len);
            let first = values.len().min(capacity - tail);
            let (right, left) = values.split_at(first);
            let base = self.buffer.as_mut_ptr();
            // SAFETY: Reserve checked len + count and refreshed the ring on growth. Starting
            // at the logical tail, both runs fit complete, vacant slots of this grant. The
            // independent shared input cannot alias these slots. Copy invokes no user code.
            unsafe {
                copy_nonoverlapping(right.as_ptr(), base.add(tail), right.len());
                copy_nonoverlapping(left.as_ptr(), base, left.len());
            }
        }
        self.len += values.len();
        Ok(())
    }

    /// Creates an empty deque without requesting storage.
    pub fn new_in(allocator: A) -> Self {
        Self {
            buffer: RawBuffer::new(allocator),
            head: 0,
            len: 0,
        }
    }

    /// Creates an empty deque with at least the requested capacity.
    pub fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_with_policy_in(capacity, allocator, ReservePolicy::exact())
    }

    /// Creates empty storage with a policy for the initial request only.
    pub fn try_with_capacity_with_policy_in(
        capacity: usize,
        allocator: A,
        policy: ReservePolicy,
    ) -> Result<Self, ReserveError> {
        let target = if capacity == 0 || size_of::<T>() == 0 {
            capacity
        } else {
            policy.target::<T>(capacity, 0)?
        };
        let buffer = RawBuffer::try_with_capacity_and_grant(target, allocator, policy.grant())?;
        Ok(Self {
            buffer,
            head: 0,
            len: 0,
        })
    }

    /// Returns the number of initialized elements.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns the number of elements that fit without another allocation.
    pub const fn usable_capacity(&self) -> usize {
        self.buffer.capacity()
    }

    /// Original exact allocation request.
    pub const fn allocation_request(&self) -> Option<AllocRequest> {
        self.buffer.allocation_request()
    }

    /// Requested bytes, or zero without an allocation.
    pub const fn requested_bytes(&self) -> usize {
        self.buffer.requested_bytes()
    }

    /// Authorized bytes, including any non-element tail.
    pub const fn granted_bytes(&self) -> usize {
        self.buffer.granted_bytes()
    }

    /// Capacity represented by the exact request.
    pub const fn requested_capacity(&self) -> usize {
        self.buffer.requested_capacity()
    }

    /// Capacity not yet occupied by values.
    pub const fn spare_capacity(&self) -> usize {
        self.usable_capacity() - self.len()
    }

    /// Reports whether the deque contains no elements.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the allocator handle held by this deque.
    pub const fn allocator(&self) -> &A {
        self.buffer.allocator()
    }

    /// Reserves enough capacity for `additional` elements.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve_with(additional, ReservePolicy::grow_exact())
    }

    /// Reserves additional element slots with the supplied one-call policy.
    pub fn try_reserve_with(
        &mut self,
        additional: usize,
        policy: ReservePolicy,
    ) -> Result<(), ReserveError> {
        let required = self
            .len
            .checked_add(additional)
            .ok_or(ReserveError::CapacityOverflow)?;
        if required <= self.usable_capacity() || size_of::<T>() == 0 {
            return Ok(());
        }
        let capacity = policy.target::<T>(required, self.requested_capacity())?;
        // SAFETY: head/len delimit the two live runs in the *old grant*, which may extend
        // beyond its request. C8 maps both into the new request; refusal keeps the old ring.
        unsafe {
            self.buffer.try_set_capacity_circular_with(
                capacity,
                self.len,
                self.head,
                policy.grant(),
            )?;
        }
        self.head = 0;
        Ok(())
    }

    /// Appends `value` to the back, returning it if storage cannot grow.
    pub fn try_push_back(&mut self, value: T) -> Result<(), PushError<T>> {
        self.try_push_back_with(value, ReservePolicy::grow_exact())
    }

    /// As [Self::try_push_back], choosing the policy for any required growth.
    pub fn try_push_back_with(
        &mut self,
        value: T,
        policy: ReservePolicy,
    ) -> Result<(), PushError<T>> {
        if self.len == self.usable_capacity()
            && let Err(error) = self.try_reserve_with(1, policy)
        {
            return Err(PushError::new(error, value));
        }
        self.commit_back(value);
        Ok(())
    }

    fn commit_back(&mut self, value: T) {
        let capacity = self.usable_capacity();
        assert!(
            self.len < capacity,
            "back insertion requires a reserved slot"
        );
        if size_of::<T>() == 0 {
            forget(value);
        } else {
            let slot = slot_for(self.head, capacity, self.len);
            // SAFETY: The checked vacant tail is within the live grant.
            unsafe { self.buffer.as_mut_ptr().add(slot).write(value) };
        }
        self.len += 1;
    }

    /// Prepends `value` to the front, returning it if storage cannot grow.
    pub fn try_push_front(&mut self, value: T) -> Result<(), PushError<T>> {
        self.try_push_front_with(value, ReservePolicy::grow_exact())
    }

    /// As [Self::try_push_front], choosing the policy for any required growth.
    pub fn try_push_front_with(
        &mut self,
        value: T,
        policy: ReservePolicy,
    ) -> Result<(), PushError<T>> {
        let Some(new_len) = self.len.checked_add(1) else {
            return Err(PushError::new(ReserveError::CapacityOverflow, value));
        };
        if new_len > self.usable_capacity()
            && let Err(error) = self.try_reserve_with(1, policy)
        {
            return Err(PushError::new(error, value));
        }
        if size_of::<T>() == 0 {
            forget(value);
            self.len = new_len;
            return Ok(());
        }
        let capacity = self.usable_capacity();
        let new_head = if self.head == 0 {
            capacity - 1
        } else {
            self.head - 1
        };
        // SAFETY: Reserve guarantees one free slot; `new_head` is the slot immediately before the
        // current circular range and is not initialized.
        unsafe { self.buffer.as_mut_ptr().add(new_head).write(value) };
        self.head = new_head;
        self.len = new_len;
        Ok(())
    }

    /// Removes and returns the front element, if present.
    pub fn pop_front(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        let slot = self.head;
        self.len -= 1;
        if self.len == 0 {
            self.head = 0;
        } else if size_of::<T>() != 0 {
            self.head = if self.head == self.usable_capacity() - 1 {
                0
            } else {
                self.head + 1
            };
        }
        let offset = if size_of::<T>() == 0 { 0 } else { slot };
        // SAFETY: The old front slot was initialized and its logical ownership was removed above.
        Some(unsafe { read(self.buffer.as_ptr().add(offset)) })
    }

    /// Removes and returns the back element, if present.
    pub fn pop_back(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        let slot = slot_for(self.head, self.usable_capacity(), self.len - 1);
        self.len -= 1;
        if self.len == 0 {
            self.head = 0;
        }
        let offset = if size_of::<T>() == 0 { 0 } else { slot };
        // SAFETY: The old back slot was initialized and its logical ownership was removed above.
        Some(unsafe { read(self.buffer.as_ptr().add(offset)) })
    }

    /// Returns a shared reference to the logical element at `index`.
    pub fn get(&self, index: usize) -> Option<&T> {
        if index >= self.len {
            return None;
        }
        let slot = slot_for(self.head, self.usable_capacity(), index);
        let offset = if size_of::<T>() == 0 { 0 } else { slot };
        // SAFETY: `index < len` selects an initialized slot within the live allocation.
        Some(unsafe { &*self.buffer.as_ptr().add(offset) })
    }

    /// Returns a mutable reference to the logical element at `index`.
    pub fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        if index >= self.len {
            return None;
        }
        let slot = slot_for(self.head, self.usable_capacity(), index);
        let offset = if size_of::<T>() == 0 { 0 } else { slot };
        // SAFETY: `&mut self` is exclusive and `index < len` selects one initialized slot.
        Some(unsafe { &mut *self.buffer.as_mut_ptr().add(offset) })
    }

    /// Inserts `value` at `index`, returning it on invalid index or allocation failure.
    pub fn try_insert(&mut self, index: usize, value: T) -> Result<(), InsertError<T>> {
        self.try_insert_with(index, value, ReservePolicy::grow_exact())
    }

    /// Checks the index before reserving with this policy, returning the value on either error.
    pub fn try_insert_with(
        &mut self,
        index: usize,
        value: T,
        policy: ReservePolicy,
    ) -> Result<(), InsertError<T>> {
        if index > self.len {
            return Err(InsertError::new(
                InsertErrorKind::OutOfBounds {
                    index,
                    len: self.len,
                },
                value,
            ));
        }
        if let Err(error) = self.try_reserve_with(1, policy) {
            return Err(InsertError::new(InsertErrorKind::Reserve(error), value));
        }
        if size_of::<T>() == 0 {
            forget(value);
            self.len += 1;
            return Ok(());
        }
        let capacity = self.usable_capacity();
        let pointer = self.buffer.as_mut_ptr();
        if index < self.len / 2 {
            let new_head = if self.head == 0 {
                capacity - 1
            } else {
                self.head - 1
            };
            for offset in 0..index {
                let source = slot_for(self.head, capacity, offset);
                let destination = slot_for(new_head, capacity, offset);
                // SAFETY: The destination is the free slot before the range or a slot vacated by
                // the preceding iteration; each source remains initialized until moved.
                unsafe {
                    let moved = read(pointer.add(source));
                    pointer.add(destination).write(moved);
                }
            }
            let destination = slot_for(new_head, capacity, index);
            // SAFETY: The prefix shift leaves exactly this slot uninitialized.
            unsafe { pointer.add(destination).write(value) };
            self.head = new_head;
        } else {
            for source_index in (index..self.len).rev() {
                let source = slot_for(self.head, capacity, source_index);
                let destination = slot_for(self.head, capacity, source_index + 1);
                // SAFETY: Backward movement opens each destination before it is written.
                unsafe {
                    let moved = read(pointer.add(source));
                    pointer.add(destination).write(moved);
                }
            }
            let destination = slot_for(self.head, capacity, index);
            // SAFETY: The suffix shift leaves exactly this slot uninitialized.
            unsafe { pointer.add(destination).write(value) };
        }
        self.len += 1;
        Ok(())
    }

    /// Removes and returns the element at `index`, or `None` when out of bounds.
    pub fn remove(&mut self, index: usize) -> Option<T> {
        if index >= self.len {
            return None;
        }
        if size_of::<T>() == 0 {
            self.len -= 1;
            // SAFETY: The aligned dangling pointer is valid for a zero-sized read; reducing the
            // logical length transfers this element's destructor ownership to the return value.
            return Some(unsafe { read(self.buffer.as_ptr()) });
        }
        let capacity = self.usable_capacity();
        let pointer = self.buffer.as_mut_ptr();
        let removed_slot = slot_for(self.head, capacity, index);
        // SAFETY: `index < len` selects an initialized value that is removed from the range below.
        let value = unsafe { read(pointer.add(removed_slot)) };
        if index < self.len / 2 {
            for destination_index in (1..=index).rev() {
                let source = slot_for(self.head, capacity, destination_index - 1);
                let destination = slot_for(self.head, capacity, destination_index);
                // SAFETY: The destination is the hole or a slot vacated by the previous iteration.
                unsafe {
                    let moved = read(pointer.add(source));
                    pointer.add(destination).write(moved);
                }
            }
            self.head = if self.head == capacity - 1 {
                0
            } else {
                self.head + 1
            };
        } else {
            for source_index in index + 1..self.len {
                let source = slot_for(self.head, capacity, source_index);
                let destination = slot_for(self.head, capacity, source_index - 1);
                // SAFETY: Forward movement fills the removed slot and then each vacated slot.
                unsafe {
                    let moved = read(pointer.add(source));
                    pointer.add(destination).write(moved);
                }
            }
        }
        self.len -= 1;
        if self.len == 0 {
            self.head = 0;
        }
        Some(value)
    }

    /// Moves the elements to the physical prefix of the existing allocation.
    ///
    /// Takes O(len) time regardless of spare capacity. No allocation, cloning,
    /// or element destruction occurs, and an existing prefix is not moved.
    pub fn make_contiguous(&mut self) -> &mut [T] {
        let capacity = self.usable_capacity();
        let base = self.buffer.as_mut_ptr();
        let mut rotate = 0;
        if self.head != 0 && self.len != 0 && size_of::<T>() != 0 {
            let first = capacity - self.head;
            if self.len <= first {
                // SAFETY: The entire live run fits before the allocation end.
                // Both ranges are aligned and in bounds, and copy handles overlap.
                // Only the prefix owns the elements afterwards (C2, C3, C7, C11).
                unsafe { copy(base.add(self.head), base, self.len) };
            } else {
                // Physical layout [B, gap, A], logical order A then B.
                let second = self.len - first;
                let gap = capacity - self.len;
                if gap >= first {
                    // SAFETY: B's destination ends at len <= head, leaving A
                    // intact. Then A fills the vacated prefix. All offsets are
                    // slots of the same exclusive allocation; copy permits
                    // overlapping B ranges. No old slot retains ownership.
                    unsafe {
                        copy(base, base.add(first), second);
                        copy(base.add(self.head), base, first);
                    }
                } else if self.head <= size_of::<[usize; 32]>() / size_of::<T>() {
                    // A short rotation of a dense ring avoids moving a long A
                    // twice. The 32-word crossover is only a tuning heuristic:
                    // gap < first < len guarantees capacity < 2 * len here.
                    // SAFETY: All capacity slots belong to this allocation.
                    // MaybeUninit preserves both live values and holes without
                    // interpreting a spare slot as T. Rotation leaves [A, B, gap].
                    let slots = unsafe {
                        slice::from_raw_parts_mut(base.cast::<MaybeUninit<T>>(), capacity)
                    };
                    slots.rotate_left(self.head);
                } else {
                    if gap != 0 {
                        // SAFETY: Slide A down across the gap, possibly onto
                        // itself, ending at len and leaving B in [0, second)
                        // untouched. Now [B, A] is initialized even for Drop T.
                        unsafe { copy(base.add(self.head), base.add(second), first) };
                    }
                    rotate = second;
                }
            }
        }
        self.head = 0;
        // SAFETY: The prefix exclusively owns len initialized elements. For
        // empty and ZST slices RawBuffer still supplies a non-null aligned base.
        let prefix = unsafe { slice::from_raw_parts_mut(base, self.len) };
        if rotate != 0 {
            prefix.rotate_left(rotate);
        }
        prefix
    }

    /// Maps each logical item in order after reserving the destination using
    /// [`ReservePolicy::known`]. Unlike cloning, the element type may change.
    pub fn try_map_in<U, B, E, F>(
        &self,
        allocator: B,
        map: F,
    ) -> Result<VecDeque<U, B>, MapBuildError<E>>
    where
        B: Release,
        F: FnMut(&T) -> Result<U, E>,
    {
        TryMapIn::try_map_in(self, allocator, map)
    }

    /// Like [`Self::try_map_in`], with explicit growth and byte authorization.
    /// Callback error indices are logical positions even when the source wraps.
    pub fn try_map_with_policy_in<U, B, E, F>(
        &self,
        allocator: B,
        policy: ReservePolicy,
        map: F,
    ) -> Result<VecDeque<U, B>, MapBuildError<E>>
    where
        B: Release,
        F: FnMut(&T) -> Result<U, E>,
    {
        TryMapIn::try_map_with_policy_in(self, allocator, policy, map)
    }

    /// Clones elements in logical order into the supplied allocator domain.
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<VecDeque<T, B>, ReserveError>
    where
        T: Clone,
    {
        <Self as TryCloneIn>::try_clone_in(self, allocator)
    }

    fn clone_storage_in<B: Release>(&self, allocator: B) -> Result<VecDeque<T, B>, ReserveError>
    where
        T: Clone,
    {
        self.try_map_with_policy_in(allocator, ReservePolicy::exact(), |value| {
            Ok::<_, Infallible>(value.clone())
        })
        .map_err(|error| match error {
            MapBuildError::Reserve(error) => error,
            MapBuildError::Element { cause, .. } => match cause {},
        })
    }

    /// Clones this deque into a cloned allocator handle's domain.
    pub fn try_clone(&self) -> Result<Self, ReserveError>
    where
        T: Clone,
        A: Clone,
    {
        <Self as TryClone>::try_clone(self)
    }

    /// Drops all elements while retaining the backing allocation.
    pub fn clear(&mut self) {
        while let Some(value) = self.pop_back() {
            drop(value);
        }
    }

    /// Appends `value` and panics if storage cannot grow.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn push_back(&mut self, value: T) {
        PanicReport::or_raise(
            self.try_push_back(value),
            const { Site::new("VecDeque::push_back") },
        );
    }

    /// Prepends `value` and panics if storage cannot grow.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn push_front(&mut self, value: T) {
        PanicReport::or_raise(
            self.try_push_front(value),
            const { Site::new("VecDeque::push_front") },
        );
    }
}

impl<T, A: Release> Drop for VecDeque<T, A> {
    fn drop(&mut self) {
        while self.len > 0 {
            let slot = slot_for(self.head, self.usable_capacity(), self.len - 1);
            self.len -= 1;
            if self.len == 0 {
                self.head = 0;
            }
            // SAFETY: The logical range is shortened before user Drop runs, so unwind cannot
            // retry the value; RawBuffer still releases its allocation during unwinding (C5–C7).
            unsafe {
                self.buffer
                    .as_mut_ptr()
                    .add(if size_of::<T>() == 0 { 0 } else { slot })
                    .drop_in_place()
            };
        }
    }
}

/// An iterator over a deque's logical order.
pub struct Iter<'a, T, A: Release> {
    deque: &'a VecDeque<T, A>,
    front: usize,
    back: usize,
}

/// A mutable iterator over a deque's logical order.
pub struct IterMut<'a, T> {
    pointer: NonNull<T>,
    head: usize,
    capacity: usize,
    front: usize,
    back: usize,
    marker: PhantomData<&'a mut T>,
}

impl<T, A: Release> VecDeque<T, A> {
    /// Returns a double-ended iterator over shared references.
    pub fn iter(&self) -> Iter<'_, T, A> {
        Iter {
            deque: self,
            front: 0,
            back: self.len,
        }
    }

    /// Returns a double-ended iterator over exclusive references.
    pub fn iter_mut(&mut self) -> IterMut<'_, T> {
        IterMut {
            pointer: NonNull::new(self.buffer.as_mut_ptr()).unwrap_or_else(NonNull::dangling),
            head: self.head,
            capacity: self.usable_capacity(),
            front: 0,
            back: self.len,
            marker: PhantomData,
        }
    }
}

impl<'a, T, A: Release> IntoIterator for &'a VecDeque<T, A> {
    type Item = &'a T;
    type IntoIter = Iter<'a, T, A>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T, A: Release> IntoIterator for &'a mut VecDeque<T, A> {
    type Item = &'a mut T;
    type IntoIter = IterMut<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<T, A: Release> IntoIterator for VecDeque<T, A> {
    type Item = T;
    type IntoIter = IntoIter<T, A>;

    fn into_iter(self) -> Self::IntoIter {
        IntoIter { inner: self }
    }
}

impl<T, A: Release> Iterator for IntoIter<T, A> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        self.inner.pop_front()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.inner.len();
        (len, Some(len))
    }
}

impl<T, A: Release> DoubleEndedIterator for IntoIter<T, A> {
    fn next_back(&mut self) -> Option<T> {
        self.inner.pop_back()
    }
}

impl<T, A: Release> ExactSizeIterator for IntoIter<T, A> {}

impl<T, A: Release> FusedIterator for IntoIter<T, A> {}

impl<'a, T, A: Release> Iterator for Iter<'a, T, A> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        if self.front == self.back {
            return None;
        }
        let index = self.front;
        self.front += 1;
        self.deque.get(index)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.back - self.front;
        (remaining, Some(remaining))
    }
}

impl<T, A: Release> DoubleEndedIterator for Iter<'_, T, A> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.front == self.back {
            return None;
        }
        self.back -= 1;
        self.deque.get(self.back)
    }
}

impl<T, A: Release> ExactSizeIterator for Iter<'_, T, A> {}

impl<T, A: Release> FusedIterator for Iter<'_, T, A> {}

impl<'a, T> Iterator for IterMut<'a, T> {
    type Item = &'a mut T;

    fn next(&mut self) -> Option<Self::Item> {
        if self.front == self.back {
            return None;
        }
        let index = self.front;
        self.front += 1;
        let slot = slot_for(self.head, self.capacity, index);
        let offset = if size_of::<T>() == 0 { 0 } else { slot };
        // SAFETY: The iterator's disjoint logical cursor yields each initialized slot once; the
        // mutable borrow marker prevents access to the deque for the iterator lifetime (C1–C3).
        Some(unsafe { &mut *self.pointer.as_ptr().add(offset) })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.back - self.front;
        (remaining, Some(remaining))
    }
}

impl<T> DoubleEndedIterator for IterMut<'_, T> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.front == self.back {
            return None;
        }
        self.back -= 1;
        let slot = slot_for(self.head, self.capacity, self.back);
        let offset = if size_of::<T>() == 0 { 0 } else { slot };
        // SAFETY: The back cursor moves inward before a unique initialized slot is borrowed.
        Some(unsafe { &mut *self.pointer.as_ptr().add(offset) })
    }
}

impl<T> ExactSizeIterator for IterMut<'_, T> {}

impl<T> FusedIterator for IterMut<'_, T> {}

fn slot_for(head: usize, capacity: usize, index: usize) -> usize {
    let until_wrap = capacity - head;
    if index >= until_wrap {
        index - until_wrap
    } else {
        head + index
    }
}

#[cfg(test)]
fn model(region_bytes: usize) -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes,
        max_alignment: 128,
        max_metadata_records: 4,
    })
    .expect("test region")
}

#[cfg(test)]
#[test]
fn all_small_layouts_return_the_physical_prefix_and_remain_editable() {
    let model = model(4096);
    let limit = if cfg!(miri) { 6 } else { 32 };
    for capacity in 0..=limit {
        for len in 0..=capacity {
            for head in 0..if len == 0 { 1 } else { capacity } {
                let mut deque = VecDeque::try_with_capacity_in(capacity, &model).expect("ring");
                // An empty ring has no live slots. Start the first push at
                // each physical offset, including non-power-of-two capacities.
                deque.head = head;
                for value in 0..len {
                    deque.try_push_back(value).expect("fits");
                }
                let mut expected: Vec<_> = (0..len).collect();
                let base = deque.buffer.as_ptr();
                let prefix = deque.make_contiguous();
                assert_eq!(prefix.as_ptr(), base);
                assert_eq!(prefix, expected);
                assert_eq!(deque.head, 0);
                assert_eq!(deque.usable_capacity(), capacity);
                assert_eq!(deque.make_contiguous(), expected);
                deque.try_push_front(100).expect("front");
                expected.insert(0, 100);
                deque.try_push_back(101).expect("back");
                expected.push(101);
                deque.try_insert(len / 2, 102).expect("insert");
                expected.insert(len / 2, 102);
                assert_eq!(
                    deque.remove(len / 2 + 1),
                    Some(expected.remove(len / 2 + 1))
                );
                assert_eq!(deque.pop_front(), Some(expected.remove(0)));
                assert_eq!(deque.pop_back(), expected.pop());
                assert!(deque.iter().copied().eq(expected));
            }
        }
    }
    assert_eq!(model.inspect_stats().live_blocks(), Some(0));
}

#[cfg(test)]
#[test]
fn sparse_moves_change_only_the_live_prefix_without_allocator_calls() {
    let capacities: &[usize] = if cfg!(miri) {
        &[32, 67]
    } else {
        &[32, 4093, 65536, 1 << 20]
    };
    for &capacity in capacities {
        let allocator = TracingAllocator::new(model(capacity * 4 + 128), 8).expect("trace");
        for head in [3, capacity - 5] {
            let mut deque =
                VecDeque::<u32, _>::try_with_capacity_in(capacity, &allocator).expect("ring");
            // SAFETY: The ring is empty; initialize even the spare words with a
            // distinctive Copy sentinel so their physical contents can be checked.
            unsafe { deque.buffer.as_mut_ptr().write_bytes(0xff, capacity) };
            deque.head = head;
            for value in 0..16_u32 {
                deque.try_push_back(value).expect("fits");
            }
            let events = allocator.try_snapshot().expect("trace");
            // SAFETY: Every u32 was initialized above; the shared slice expires
            // before make_contiguous and the snapshot owns an independent copy.
            let before = unsafe { slice::from_raw_parts(deque.buffer.as_ptr(), capacity) }.to_vec();
            assert!(deque.make_contiguous().iter().copied().eq(0..16));
            // SAFETY: The moves only copied initialized u32s. This observes
            // spare bytes, not extra owners of a destructor-bearing element.
            let after = unsafe { slice::from_raw_parts(deque.buffer.as_ptr(), capacity) };
            assert_eq!(&after[16..], &before[16..]);
            assert_eq!(before.iter().zip(after).filter(|(a, b)| a != b).count(), 16);
            assert_eq!(events, allocator.try_snapshot().expect("trace"));
        }
        assert!(!allocator.is_overflowed());
    }
}

#[cfg(test)]
#[repr(align(128))]
#[derive(Debug)]
struct Aligned<'a> {
    id: usize,
    drops: &'a [Cell<usize>; 9],
}

#[cfg(test)]
impl Drop for Aligned<'_> {
    fn drop(&mut self) {
        self.drops[self.id].set(self.drops[self.id].get() + 1);
    }
}

#[cfg(test)]
#[test]
fn every_aligned_element_is_dropped_exactly_once_in_each_layout() {
    let model = model(4096);
    for (head, len) in [(1, 8), (6, 5), (2, 8), (5, 8), (4, 9)] {
        let drops = [const { Cell::new(0) }; 9];
        let mut deque = VecDeque::try_with_capacity_in(9, &model).expect("ring");
        deque.head = head;
        for id in 0..len {
            deque
                .try_push_back(Aligned { id, drops: &drops })
                .expect("fits");
        }
        let prefix = deque.make_contiguous();
        assert!(prefix.iter().map(|value| value.id).eq(0..len));
        assert!(prefix.as_ptr().is_aligned());
        assert!(drops.iter().all(|count| count.get() == 0));
        drop(deque);
        assert!(drops[..len].iter().all(|count| count.get() == 1));
    }
    assert_eq!(model.inspect_stats().live_blocks(), Some(0));
}

#[cfg(test)]
#[derive(Debug)]
struct Zst;

#[cfg(test)]
static DROPS: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
impl Drop for Zst {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
#[test]
fn zst_contiguous_preserves_all_logical_drops() {
    let model = model(128);
    let mut deque = VecDeque::new_in(&model);
    for _ in 0..17 {
        deque.try_push_front(Zst).expect("ZST");
    }
    assert_eq!(deque.make_contiguous().len(), 17);
    assert_eq!(model.inspect_stats().live_blocks(), Some(0));
    assert_eq!(DROPS.load(Ordering::Relaxed), 0);
    drop(deque);
    assert_eq!(DROPS.load(Ordering::Relaxed), 17);
}

#[cfg(test)]
#[test]
fn whole_copy_matches_std_at_every_small_tail_and_preserves_head_on_a_hit() {
    let allocator = model(4096);
    let bounded = ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 0 });
    let inputs = [97u16; 10];
    let largest = if cfg!(miri) { 3 } else { 8 };
    for cap in 1..=largest {
        for head in 0..cap {
            for len in 0..=cap {
                for count in 0..=cap + 1 {
                    let mut d =
                        VecDeque::try_with_capacity_in(cap, &allocator).expect("valid small ring");
                    d.head = head;
                    let mut std = StdDeque::new();
                    for n in 0..len {
                        d.try_push_back_with(n as u16, bounded)
                            .expect("valid small ring");
                        std.push_back(n as u16);
                    }
                    let old = d.buffer.as_ptr();
                    let slice = &inputs[..count];
                    if len + count <= cap {
                        d.try_extend_from_slice_with(slice, bounded)
                            .expect("valid small ring");
                        assert_eq!(d.head, head);
                        assert_eq!(d.buffer.as_ptr(), old);
                    } else {
                        assert!(matches!(
                            d.try_extend_from_slice_with(slice, bounded),
                            Err(ReserveError::GrantCeilingTooSmall { .. })
                        ));
                        assert!(d.iter().eq(std.iter()));
                        assert_eq!(d.head, head);
                        assert_eq!(d.buffer.as_ptr(), old);
                        d.try_extend_from_slice(slice).expect("valid small ring");
                        assert_eq!(d.head, 0);
                    }
                    std.extend(slice);
                    assert!(d.iter().eq(std.iter()));
                }
            }
        }
    }
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[cfg(feature = "serde")]
impl<T, A> Serialize for VecDeque<T, A>
where
    A: Release,
    T: Serialize,
{
    fn serialize<Out: Serializer>(&self, serializer: Out) -> Result<Out::Ok, Out::Error> {
        let mut output = serializer.serialize_seq(Some(self.len()))?;
        for value in self.iter() {
            output.serialize_element(value)?;
        }
        output.end()
    }
}
