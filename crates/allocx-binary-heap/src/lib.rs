//! A fallible max-heap backed by an allocator-aware vector.
//! All growth uses the allocator handle supplied at construction.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(feature = "serde")]
pub use serde_impl::BinaryHeapDeserializeSeed;

pub use allocx_core::PushError;

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicReport, Site};

#[cfg(feature = "serde")]
use serde::{Serialize, Serializer, ser::SerializeSeq};

use core::{
    cmp::Ordering,
    mem::MaybeUninit,
    ptr::{read, write},
    slice,
};

use allocx_core::{
    AllocRequest, AllocatorAware, CollectError, NewIn, Release, ReserveError, TryClone, TryCloneIn,
    TryExtend, TryFromIterIn, TryPush, TryReserve, TryWithCapacityIn, typed::ReservePolicy,
};
use allocx_vec::{ExchangeError, IntoIter, Vec};

/// A failure before any values have moved from a batch into the heap.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum BatchError {
    /// The heap and batch lengths cannot be added.
    CapacityOverflow,
    /// The caller did not provide enough index slots.
    ScratchTooSmall {
        /// Number of `usize` slots needed, including the original heap.
        required: usize,
    },
    /// The vector exchange failed, preserving the underlying reservation error.
    Exchange(ExchangeError),
}

/// A max binary heap backed by `allocx_vec::Vec`.
pub struct BinaryHeap<T, A: Release> {
    values: Vec<T, A>,
}

/// A partial BinaryHeap, the rejected element, and the iterator after that element.
pub type TryFromIterError<T, A, I> = CollectError<BinaryHeap<T, A>, T, I>;

impl<T, A: Release> AllocatorAware for BinaryHeap<T, A> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<T: Clone, A: Release> TryCloneIn for BinaryHeap<T, A> {
    type Cloned<B: Release> = BinaryHeap<T, B>;

    fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Self::Cloned<B>, ReserveError> {
        self.clone_storage_in(allocator)
    }
}

impl<T: Clone, A: Release + Clone> TryClone for BinaryHeap<T, A> {
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        <Self as TryCloneIn>::try_clone_in(self, self.allocator().clone())
    }
}

impl<T, A: Release> NewIn for BinaryHeap<T, A> {
    fn new_in(allocator: A) -> Self {
        Self::new_in(allocator)
    }
}

impl<T, A: Release> TryWithCapacityIn for BinaryHeap<T, A> {
    fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_in(capacity, allocator)
    }
}

impl<T, A: Release> TryReserve for BinaryHeap<T, A> {
    fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve(additional)
    }
}

impl<T: Ord, A: Release> TryPush<T> for BinaryHeap<T, A> {
    fn try_push(&mut self, value: T) -> Result<(), PushError<T>> {
        self.try_push(value)
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> BinaryHeap<T, A> {
    /// Like [`Self::try_with_capacity_in`], but panics if the requested capacity cannot be reserved.
    #[track_caller]
    pub fn with_capacity_in(capacity: usize, allocator: A) -> Self {
        PanicReport::or_raise(
            Self::try_with_capacity_in(capacity, allocator),
            const { Site::new("BinaryHeap::with_capacity_in") },
        )
    }

    /// Like [`Self::try_reserve`], but panics if growth fails.
    #[track_caller]
    pub fn reserve(&mut self, additional: usize) {
        PanicReport::or_raise(
            self.try_reserve(additional),
            const { Site::new("BinaryHeap::reserve") },
        );
    }
}

impl<T, A: Release> BinaryHeap<T, A> {
    /// Creates an empty heap without requesting storage.
    pub fn new_in(allocator: A) -> Self {
        Self {
            values: Vec::new_in(allocator),
        }
    }

    /// Creates an empty heap with at least the requested capacity.
    pub fn try_with_capacity_in(capacity: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_with_policy_in(capacity, allocator, ReservePolicy::exact())
    }

    /// Creates empty storage with a policy for the initial request only.
    pub fn try_with_capacity_with_policy_in(
        capacity: usize,
        allocator: A,
        policy: ReservePolicy,
    ) -> Result<Self, ReserveError> {
        let values = Vec::try_with_capacity_with_policy_in(capacity, allocator, policy)?;
        Ok(Self { values })
    }

    /// Returns the number of elements in the heap.
    pub const fn len(&self) -> usize {
        self.values.len()
    }

    /// Reports whether the heap is empty.
    pub const fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Returns the number of elements that fit without another allocation.
    pub const fn usable_capacity(&self) -> usize {
        self.values.usable_capacity()
    }

    /// Reserves slots without comparing values; new requests use geometric growth with exact authorization.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve_with(additional, ReservePolicy::grow_exact())
    }

    /// Reserves additional element slots with the supplied one-call policy.
    pub fn try_reserve_with(
        &mut self,
        additional: usize,
        policy: ReservePolicy,
    ) -> Result<(), ReserveError> {
        self.values.try_reserve_with(additional, policy)
    }

    /// Original exact allocation request.
    pub const fn allocation_request(&self) -> Option<AllocRequest> {
        self.values.allocation_request()
    }

    /// Requested bytes, or zero without an allocation.
    pub const fn requested_bytes(&self) -> usize {
        self.values.requested_bytes()
    }

    /// Authorized bytes, including any non-element tail.
    pub const fn granted_bytes(&self) -> usize {
        self.values.granted_bytes()
    }

    /// Capacity represented by the exact request.
    pub const fn requested_capacity(&self) -> usize {
        self.values.requested_capacity()
    }

    /// Capacity not yet occupied by values.
    pub const fn spare_capacity(&self) -> usize {
        self.usable_capacity() - self.len()
    }

    /// Returns the allocator handle held by the backing vector.
    pub const fn allocator(&self) -> &A {
        self.values.allocator()
    }

    /// Returns an iterator in the heap's internal order.
    pub fn iter(&self) -> slice::Iter<'_, T> {
        self.values.iter()
    }

    /// Clones the heap into an explicitly supplied allocator domain.
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<BinaryHeap<T, B>, ReserveError>
    where
        T: Clone,
    {
        <Self as TryCloneIn>::try_clone_in(self, allocator)
    }

    fn clone_storage_in<B: Release>(&self, allocator: B) -> Result<BinaryHeap<T, B>, ReserveError>
    where
        T: Clone,
    {
        Ok(BinaryHeap {
            values: self
                .values
                .try_clone_with_policy_in(allocator, ReservePolicy::exact())?,
        })
    }

    /// Clones this heap into a cloned allocator handle's domain.
    pub fn try_clone(&self) -> Result<Self, ReserveError>
    where
        T: Clone,
        A: Clone,
    {
        <Self as TryClone>::try_clone(self)
    }

    /// Drops all elements while retaining the backing allocation.
    pub fn clear(&mut self) {
        self.values.clear();
    }
}

impl<T: Ord, A: Release> TryExtend<T> for BinaryHeap<T, A> {
    fn try_extend<I: Iterator<Item = T>>(&mut self, input: &mut I) -> Result<(), PushError<T>> {
        BinaryHeap::try_extend(self, input)
    }
}

impl<T: Ord, A: Release> TryFromIterIn for BinaryHeap<T, A> {
    type Item = T;
    type Error<I: Iterator<Item = T>> = TryFromIterError<T, A, I>;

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
impl<T: Ord, A: Release + Default> FromIterator<T> for BinaryHeap<T, A> {
    #[track_caller]
    fn from_iter<I: IntoIterator<Item = T>>(input: I) -> Self {
        PanicReport::or_raise(
            <Self as TryFromIterIn>::try_from_iter(input),
            const { Site::new("BinaryHeap::from_iter") },
        )
    }
}

#[cfg(feature = "panic-api")]
impl<T: Ord, A: Release> Extend<T> for BinaryHeap<T, A> {
    #[track_caller]
    fn extend<I: IntoIterator<Item = T>>(&mut self, input: I) {
        let mut tail = input.into_iter();
        let result = TryExtend::try_extend(self, &mut tail).map_err(|error| error.panic_cause());
        if let Err(cause) = result {
            drop(tail);
            PanicReport::raise(PanicReport::new(
                const { Site::new("BinaryHeap::extend") },
                cause,
            ));
        }
    }
}

impl<T: Ord, A: Release> BinaryHeap<T, A> {
    /// Builds one item at a time, without reserving the iterator's size hint.
    /// Failure returns the committed prefix, rejected item and unconsumed tail.
    pub fn try_from_iter_in<I: IntoIterator<Item = T>>(
        input: I,
        allocator: A,
    ) -> Result<Self, TryFromIterError<T, A, I::IntoIter>> {
        <Self as TryFromIterIn>::try_from_iter_in(input, allocator)
    }

    /// Pushes items in input order, restoring heap order after every push.
    /// The prefix remains committed; `input` is just past the returned item.
    pub fn try_extend<I: Iterator<Item = T>>(&mut self, input: &mut I) -> Result<(), PushError<T>> {
        self.try_extend_with(input, ReservePolicy::grow_exact())
    }

    /// As [Self::try_extend], using the same policy for each push in this call.
    pub fn try_extend_with<I: Iterator<Item = T>>(
        &mut self,
        input: &mut I,
        policy: ReservePolicy,
    ) -> Result<(), PushError<T>> {
        for item in input {
            self.try_push_with(item, policy)?;
        }
        Ok(())
    }

    /// Returns the greatest element, if present.
    pub fn peek(&self) -> Option<&T> {
        self.values.first()
    }

    /// Builds a max-heap in linear time, retaining the vector's allocation and allocator.
    ///
    /// If comparison panics, the consumed vector still owns all initialized values.
    pub fn from_vec(mut values: Vec<T, A>) -> Self {
        heapify_by(values.as_mut_slice(), Ord::cmp);
        Self { values }
    }

    /// Appends all values atomically, leaving `batch` empty with its capacity intact.
    ///
    /// For a nonempty batch, `order` must contain at least `self.len() + batch.len()`
    /// words. Its previous contents are ignored and its contents on failure are
    /// unspecified. Planning and commit together take linear time in the total
    /// length. Only growth of the heap's vector may allocate.
    ///
    /// All comparisons precede the single possible reservation. An error or a
    /// comparison panic preserves both vectors' order, length and capacity; side
    /// effects of comparison itself (including interior mutation) are not undone.
    pub fn try_append_batch<B: Release>(
        &mut self,
        batch: &mut Vec<T, B>,
        order: &mut [usize],
    ) -> Result<(), BatchError> {
        self.try_append_batch_with(batch, order, ReservePolicy::grow_exact())
    }

    /// As [Self::try_append_batch], applying the policy only at the single reservation point,
    /// after every comparison and before any ownership transfer.
    pub fn try_append_batch_with<B: Release>(
        &mut self,
        batch: &mut Vec<T, B>,
        order: &mut [usize],
        policy: ReservePolicy,
    ) -> Result<(), BatchError> {
        if batch.is_empty() {
            return Ok(());
        }
        let old_len = self.len();
        let required = old_len
            .checked_add(batch.len())
            .ok_or(BatchError::CapacityOverflow)?;
        let order = order
            .get_mut(..required)
            .ok_or(BatchError::ScratchTooSmall { required })?;
        for (index, slot) in order.iter_mut().enumerate() {
            *slot = index;
        }
        // Floyd only swaps initialized indices. Even an inconsistent comparator
        // cannot manufacture an invalid index or destroy the permutation.
        let at = |index: usize| {
            if index < old_len {
                &self.values[index]
            } else {
                &batch[index - old_len]
            }
        };
        heapify_by(order, |&a, &b| at(a).cmp(at(b)));

        self.values
            .try_exchange_range_with(old_len..old_len, batch, policy)
            .map_err(BatchError::Exchange)?;
        apply_permutation(self.values.as_mut_slice(), order);
        Ok(())
    }

    /// Inserts a value after calculating its complete sift-up path.
    pub fn try_push(&mut self, value: T) -> Result<(), PushError<T>> {
        self.try_push_with(value, ReservePolicy::grow_exact())
    }

    /// Reserves with this policy before comparing. Comparison panic keeps the old order
    /// and length, but does not undo an already successful reservation.
    pub fn try_push_with(&mut self, value: T, policy: ReservePolicy) -> Result<(), PushError<T>> {
        if let Err(error) = self.try_reserve_with(1, policy) {
            return Err(PushError::new(error, value));
        }
        let mut destination = self.len();
        while destination > 0 {
            let parent = (destination - 1) / 2;
            let Some(parent_value) = self.values.get(parent) else {
                break;
            };
            if value.cmp(parent_value) != Ordering::Greater {
                break;
            }
            destination = parent;
        }
        self.commit_push(value, destination);
        Ok(())
    }

    #[inline]
    fn commit_push(&mut self, value: T, destination: usize) {
        let original_len = self.len();
        assert!(
            self.values.try_push_reserved(value).is_ok(),
            "reserved heap slot missing"
        );
        let values = self.values.as_mut_slice();
        let mut current = original_len;
        while current > destination {
            let parent = (current - 1) / 2;
            values.swap(current, parent);
            current = parent;
        }
    }

    /// Removes and returns the greatest element after calculating the full sift-down path.
    #[inline]
    pub fn pop(&mut self) -> Option<T> {
        let len = self.len();
        if len == 0 {
            return None;
        }
        let last = len - 1;
        if last == 0 {
            return self.values.pop();
        }

        let mut path = MaybeUninit::<[usize; usize::BITS as usize]>::uninit();
        let path_ptr = path.as_mut_ptr().cast::<usize>();
        let values_ptr = self.values.as_slice().as_ptr();
        let last_value = self.values.get(last)?;
        let mut path_len = 0usize;
        let target_depth;
        let mut current = 0usize;
        loop {
            if current >= last / 2 {
                target_depth = path_len;
                break;
            }
            let left = current * 2 + 1;
            let right = left + 1;
            let mut child = left;
            if right < last {
                // SAFETY: `current < last / 2` ensures both child indexes are below `last`.
                let (left_value, right_value) =
                    unsafe { (&*values_ptr.add(left), &*values_ptr.add(right)) };
                if left_value.cmp(right_value) == Ordering::Less {
                    child = right;
                }
            }
            // An early root check avoids a full descent when the replacement fits immediately.
            if path_len == 0 {
                // SAFETY: The selected child is below `last` and remains initialized until commit.
                let child_value = unsafe { &*values_ptr.add(child) };
                if last_value.cmp(child_value) != Ordering::Less {
                    target_depth = 0;
                    break;
                }
            }
            if path_len == usize::BITS as usize {
                target_depth = path_len;
                break;
            }
            // SAFETY: `path_len` is below the fixed scratch capacity; each descent initializes
            // the next entry before the later reads bounded by `path_len`.
            unsafe { path_ptr.add(path_len).write(child) };
            path_len += 1;
            current = child;
        }

        let mut target_depth = target_depth;
        if path_len > 1 {
            // SAFETY: Every path index below `path_len` was initialized during the descent.
            let deepest_child = unsafe { path_ptr.add(path_len - 1).read() };
            // SAFETY: The last selected child index is below `last` and remains initialized.
            let deepest_value = unsafe { &*values_ptr.add(deepest_child) };
            if last_value.cmp(deepest_value) != Ordering::Less {
                let mut low = 1usize;
                let mut high = path_len - 1;
                while low < high {
                    let middle = low + (high - low) / 2;
                    // SAFETY: `middle < path_len`, so this entry was initialized above.
                    let child = unsafe { path_ptr.add(middle).read() };
                    // SAFETY: Every path child index is below `last`.
                    let child_value = unsafe { &*values_ptr.add(child) };
                    if last_value.cmp(child_value) == Ordering::Less {
                        low = middle + 1;
                    } else {
                        high = middle;
                    }
                }
                target_depth = low;
            } else {
                target_depth = path_len;
            }
        } else if path_len == 1 {
            target_depth = 1;
        }

        let candidate = self.values.pop()?;
        let pointer = self.values.as_mut_slice().as_mut_ptr();
        // SAFETY: Every comparison has completed. The exclusive slice borrow covers the full
        // initialized prefix, and the non-panicking move sequence below closes the root hole.
        let maximum = unsafe { read(pointer) };
        let mut current = 0usize;
        for index in 0..target_depth {
            // SAFETY: `index < target_depth <= path_len`, so this entry was initialized above.
            let child = unsafe { path_ptr.add(index).read() };
            // SAFETY: Each recorded child is initialized and follows the current hole. Reading it
            // advances the hole down one level; no user code or unwind point occurs in this loop.
            unsafe {
                let value = read(pointer.add(child));
                write(pointer.add(current), value);
            }
            current = child;
        }
        // SAFETY: `current` is the final hole inside the shortened Vec prefix.
        unsafe { write(pointer.add(current), candidate) };
        Some(maximum)
    }

    /// Consumes the heap and sorts its elements in ascending order in the same allocation.
    pub fn into_sorted_vec(self) -> Vec<T, A> {
        let mut values = self.values;
        heap_sort(values.as_mut_slice());
        values
    }

    /// Inserts a value and panics if storage cannot grow.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn push(&mut self, value: T) {
        PanicReport::or_raise(
            self.try_push(value),
            const { Site::new("BinaryHeap::push") },
        );
    }
}

impl<T, A: Release> IntoIterator for BinaryHeap<T, A> {
    type Item = T;
    type IntoIter = IntoIter<T, A>;

    fn into_iter(self) -> Self::IntoIter {
        self.values.into_iter()
    }
}

impl<'a, T, A: Release> IntoIterator for &'a BinaryHeap<T, A> {
    type Item = &'a T;
    type IntoIter = slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

// order[destination] names its source in the concatenated array. Following
// each cycle moves a source into its destination and marks that edge done.
// The final slot already holds the first element, so it needs no swap.
fn apply_permutation<T>(values: &mut [T], order: &mut [usize]) {
    for start in 0..order.len() {
        // Both fixed points and cycles already completed need no writes.
        if order[start] == start {
            continue;
        }
        let mut current = start;
        loop {
            let source = order[current];
            order[current] = current;
            if source == start {
                break;
            }
            values.swap(current, source);
            current = source;
        }
    }
}

fn heapify_by<T, F: Fn(&T, &T) -> Ordering>(values: &mut [T], compare: F) {
    let end = values.len();
    for root in (0..end / 2).rev() {
        sift_down_by(values, root, end, &compare);
    }
}

fn sift_down_by<T, F: Fn(&T, &T) -> Ordering>(
    values: &mut [T],
    root: usize,
    end: usize,
    compare: &F,
) {
    let mut current = root;
    loop {
        if current >= end / 2 || end < 2 {
            return;
        }
        let left = current * 2 + 1;
        let right = left + 1;
        let mut child = left;
        if right < end {
            let Some(left_value) = values.get(left) else {
                return;
            };
            let Some(right_value) = values.get(right) else {
                return;
            };
            if compare(left_value, right_value) == Ordering::Less {
                child = right;
            }
        }
        let should_swap = match (values.get(current), values.get(child)) {
            (Some(parent), Some(child_value)) => compare(parent, child_value) == Ordering::Less,
            _ => false,
        };
        if !should_swap {
            return;
        }
        values.swap(current, child);
        current = child;
    }
}

fn heap_sort<T: Ord>(values: &mut [T]) {
    let len = values.len();
    if len > 1 {
        for end in (1..len).rev() {
            values.swap(0, end);
            sift_down_by(values, 0, end, &Ord::cmp);
        }
    }
}

#[cfg(feature = "serde")]
impl<T, A> Serialize for BinaryHeap<T, A>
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

#[cfg(feature = "serde")]
mod serde_impl {
    use core::{
        fmt::{self, Formatter},
        marker::PhantomData,
    };

    use allocx_core::Release;
    use serde::{
        Deserialize, Deserializer,
        de::{DeserializeSeed, Error, SeqAccess, Visitor},
    };

    use crate::BinaryHeap;

    /// Decodes the logical elements into a BinaryHeap in the caller's domain.
    pub struct BinaryHeapDeserializeSeed<T, A> {
        allocator: A,
        marker: PhantomData<fn() -> T>,
    }

    impl<T, A> BinaryHeapDeserializeSeed<T, A> {
        /// Uses this allocator for all storage owned by the result.
        pub const fn new(allocator: A) -> Self {
            Self {
                allocator,
                marker: PhantomData,
            }
        }
    }

    impl<'de, T, A> DeserializeSeed<'de> for BinaryHeapDeserializeSeed<T, A>
    where
        A: Release,
        T: Ord + Deserialize<'de>,
    {
        type Value = BinaryHeap<T, A>;

        fn deserialize<D: Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Self::Value, D::Error> {
            deserializer.deserialize_seq(self)
        }
    }

    impl<'de, T, A> Visitor<'de> for BinaryHeapDeserializeSeed<T, A>
    where
        A: Release,
        T: Ord + Deserialize<'de>,
    {
        type Value = BinaryHeap<T, A>;

        fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
            f.write_str("a sequence")
        }

        fn visit_seq<In: SeqAccess<'de>>(self, mut input: In) -> Result<Self::Value, In::Error> {
            let mut out = BinaryHeap::new_in(self.allocator);
            while let Some(value) = input.next_element()? {
                out.try_push(value)
                    .map_err(|e| In::Error::custom(e.error()))?;
            }
            Ok(out)
        }
    }
}
