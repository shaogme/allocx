use core::{
    iter::FusedIterator,
    marker::PhantomData,
    mem::{MaybeUninit, forget, size_of},
    ptr::{NonNull, read},
    slice,
};

use allocx_core::{
    AllocatorAware, CollectError, InsertError, InsertErrorKind, NewIn, PushError, RawBuffer,
    Release, ReserveError, TryClone, TryCloneIn, TryExtend, TryFromIterIn, TryInsertAt,
    TryPushBack, TryPushFront, TryReserve, TryWithCapacityIn,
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
    fn from_iter<I: IntoIterator<Item = T>>(input: I) -> Self {
        <Self as TryFromIterIn>::try_from_iter(input)
            .unwrap_or_else(|_| panic!("allocx: VecDeque::from_iter failed"))
    }
}

#[cfg(feature = "panic-api")]
impl<T, A: Release> Extend<T> for VecDeque<T, A> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, input: I) {
        TryExtend::try_extend(self, &mut input.into_iter())
            .unwrap_or_else(|_| panic!("allocx: VecDeque::extend failed"));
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
        for item in input {
            self.try_push_back(item)?;
        }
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
        let buffer = RawBuffer::try_with_capacity(capacity, allocator)?;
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
    pub const fn capacity(&self) -> usize {
        self.buffer.capacity()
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
        let doubled = self.capacity().checked_mul(2).unwrap_or(maximum);
        let capacity = doubled.max(4).min(maximum).max(required);
        // SAFETY: `head` and `len` describe exactly the initialized circular range; raw storage
        // allocates before moving it and preserves the old range on allocation failure (C1–C7, C11).
        unsafe {
            self.buffer
                .try_set_capacity_circular(capacity, self.len, self.head)?;
        }
        self.head = 0;
        Ok(())
    }

    /// Appends `value` to the back, returning it if storage cannot grow.
    pub fn try_push_back(&mut self, value: T) -> Result<(), PushError<T>> {
        let Some(new_len) = self.len.checked_add(1) else {
            return Err(PushError::new(ReserveError::CapacityOverflow, value));
        };
        if new_len > self.capacity()
            && let Err(error) = self.try_reserve(1)
        {
            return Err(PushError::new(error, value));
        }
        if size_of::<T>() == 0 {
            forget(value);
            self.len = new_len;
            return Ok(());
        }
        let slot = slot_for(self.head, self.capacity(), self.len);
        // SAFETY: Reserve guarantees `slot` is an uninitialized element slot in the live block.
        unsafe { self.buffer.as_mut_ptr().add(slot).write(value) };
        self.len = new_len;
        Ok(())
    }

    /// Prepends `value` to the front, returning it if storage cannot grow.
    pub fn try_push_front(&mut self, value: T) -> Result<(), PushError<T>> {
        let Some(new_len) = self.len.checked_add(1) else {
            return Err(PushError::new(ReserveError::CapacityOverflow, value));
        };
        if new_len > self.capacity()
            && let Err(error) = self.try_reserve(1)
        {
            return Err(PushError::new(error, value));
        }
        if size_of::<T>() == 0 {
            forget(value);
            self.len = new_len;
            return Ok(());
        }
        let capacity = self.capacity();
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
            self.head = if self.head == self.capacity() - 1 {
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
        let slot = slot_for(self.head, self.capacity(), self.len - 1);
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
        let slot = slot_for(self.head, self.capacity(), index);
        let offset = if size_of::<T>() == 0 { 0 } else { slot };
        // SAFETY: `index < len` selects an initialized slot within the live allocation.
        Some(unsafe { &*self.buffer.as_ptr().add(offset) })
    }

    /// Returns a mutable reference to the logical element at `index`.
    pub fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        if index >= self.len {
            return None;
        }
        let slot = slot_for(self.head, self.capacity(), index);
        let offset = if size_of::<T>() == 0 { 0 } else { slot };
        // SAFETY: `&mut self` is exclusive and `index < len` selects one initialized slot.
        Some(unsafe { &mut *self.buffer.as_mut_ptr().add(offset) })
    }

    /// Inserts `value` at `index`, returning it on invalid index or allocation failure.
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
        let capacity = self.capacity();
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
        let capacity = self.capacity();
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

    /// Rotates the backing slots in place so logical elements occupy a contiguous prefix.
    pub fn make_contiguous(&mut self) -> &mut [T] {
        if size_of::<T>() != 0 && self.head != 0 {
            let capacity = self.capacity();
            // SAFETY: The allocation contains `capacity` slots. `MaybeUninit<T>` permits the
            // rotation to move initialized values and uninitialized gaps without reading `T`.
            let slots = unsafe {
                slice::from_raw_parts_mut(
                    self.buffer.as_mut_ptr().cast::<MaybeUninit<T>>(),
                    capacity,
                )
            };
            slots.rotate_left(self.head);
            self.head = 0;
        }
        // SAFETY: Exactly the first `len` slots are now initialized and uniquely borrowed.
        unsafe { slice::from_raw_parts_mut(self.buffer.as_mut_ptr(), self.len) }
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
        let mut clone = VecDeque::try_with_capacity_in(self.len, allocator)?;
        for value in self.iter() {
            if let Err(error) = clone.try_push_back(value.clone()) {
                return Err(error.error());
            }
        }
        Ok(clone)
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

    #[cfg(feature = "panic-api")]
    /// Appends `value` and panics if storage cannot grow.
    pub fn push_back(&mut self, value: T) {
        if self.try_push_back(value).is_err() {
            panic!("allocx: VecDeque::push_back failed");
        }
    }

    #[cfg(feature = "panic-api")]
    /// Prepends `value` and panics if storage cannot grow.
    pub fn push_front(&mut self, value: T) {
        if self.try_push_front(value).is_err() {
            panic!("allocx: VecDeque::push_front failed");
        }
    }
}

impl<T, A: Release> Drop for VecDeque<T, A> {
    fn drop(&mut self) {
        while self.len > 0 {
            let slot = slot_for(self.head, self.capacity(), self.len - 1);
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
            capacity: self.capacity(),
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
