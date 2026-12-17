//! Typed ownership of a contiguous initialized prefix.
//!
//! The allocator, exact request and live values move together. This is not a
//! way to adopt borrowed slots, a ring, or a raw block of unknown provenance.
//! Reserved operations never grow the allocation.

use core::{
    iter::FusedIterator,
    mem::{ManuallyDrop, size_of},
    ops::Range,
    ptr::{copy, copy_nonoverlapping, read, swap_nonoverlapping},
    slice,
};

use crate::{
    AllocRequest, BuildError, ExactOnly, RawBuffer, Release, ReserveError, typed::GrantPolicy,
};

/// Owns exactly the first `len` values in its storage. Cleanup retires them
/// from the back before calling their destructors. A panic during drop can
/// leak remaining values, but the storage is still released on unwind.
///
/// ```compile_fail,E0502
/// use allocx_core::{typed::Prefix, Release};
/// fn resize_with_view<A: Release>(p: &mut Prefix<u32, A>) {
///     let view = p.as_slice();
///     let _ = p.try_set_capacity(0);
///     assert!(view.is_empty());
/// }
/// ```
/// ```compile_fail,E0616
/// use allocx_core::{typed::Prefix, Release};
/// fn forge<A: Release>(p: &mut Prefix<u32, A>) { p.len = 1; }
/// ```
/// ```compile_fail,E0382
/// use allocx_core::{typed::Prefix, Release};
/// fn consume_twice<A: Release>(p: Prefix<u32, A>) {
///     drop(p.into_remainder());
///     drop(p);
/// }
/// ```
///
/// Thread safety requires both the element and the endpoint to qualify.
/// ```compile_fail,E0277
/// use allocx_core::{typed::Prefix, Release};
/// fn send<T: Send>() {}
/// fn bad_value<A: Release + Send>() { send::<Prefix<*mut u8, A>>(); }
/// ```
/// ```compile_fail,E0277
/// use allocx_core::{typed::Prefix, Release};
/// fn sync<T: Sync>() {}
/// fn bad_value<A: Release + Sync>() { sync::<Prefix<core::cell::Cell<u8>, A>>(); }
/// ```
/// ```compile_fail,E0277
/// use allocx_core::{typed::Prefix, Release};
/// fn send<T: Send>() {}
/// fn missing_bound<A: Release>() { send::<Prefix<u8, A>>(); }
/// ```
/// ```compile_fail,E0277
/// use allocx_core::{typed::Prefix, Release};
/// fn sync<T: Sync>() {}
/// fn missing_bound<A: Release>() { sync::<Prefix<u8, A>>(); }
/// ```
/// ```compile_fail,E0597
/// use allocx_core::{typed::Prefix, Release};
/// fn borrowed<A: Release>(a: A) {
///     let mut p = Prefix::new(a);
///     p.try_set_capacity(1).unwrap();
///     { let value = 42; p.try_push_reserved(&value).unwrap(); }
///     drop(p);
/// }
/// ```
pub struct Prefix<T, A: Release> {
    raw: RawBuffer<T, A>,
    len: usize,
}

/// Owns a range of remaining values and the original storage.
/// Drops remaining values from the front, then releases storage.
pub struct Remainder<T, A: Release> {
    raw: RawBuffer<T, A>,
    live: Range<usize>,
}

/// Exclusive access to a detached suffix. Dropping it destroys remaining
/// values from the front without releasing the block. Forgetting it abandons
/// those values; the prefix never needs a fixup.
///
/// ```compile_fail,E0499
/// use allocx_core::{typed::Prefix, Release};
/// fn reuse<A: Release>(p: &mut Prefix<u32, A>) {
///     let tail = p.take_tail(0);
///     p.pop();
///     drop(tail);
/// }
/// ```
pub struct Tail<'a, T, A: Release> {
    raw: &'a mut RawBuffer<T, A>,
    live: Range<usize>,
}

impl<T, A: Release> Prefix<T, A> {
    /// Takes the handle without allocating.
    pub fn new(allocator: A) -> Self {
        Self {
            raw: RawBuffer::new(allocator),
            len: 0,
        }
    }

    /// Reserves slots, returning the original handle on failure.
    #[inline(always)]
    pub fn try_with_capacity_recovering_allocator(
        capacity: usize,
        allocator: A,
    ) -> Result<Self, (ReserveError, A)> {
        let raw = RawBuffer::try_with_capacity_recovering_allocator(capacity, allocator)?;
        Ok(Self { raw, len: 0 })
    }

    /// Constructs a vacant prefix or negotiates one block for the selected layout.
    #[inline]
    pub fn try_with_grant(
        capacity: usize,
        allocator: A,
        grant: GrantPolicy,
    ) -> Result<Self, ReserveError> {
        Ok(Self {
            raw: RawBuffer::try_with_capacity_and_grant(capacity, allocator, grant)?,
            len: 0,
        })
    }

    /// Owns one value, or returns both inputs unchanged on refusal.
    #[inline(always)]
    pub fn try_one_in(value: T, allocator: A) -> Result<Self, BuildError<T, A>> {
        let mut owner = match Self::try_with_capacity_recovering_allocator(1, allocator) {
            Ok(owner) => owner,
            Err((error, allocator)) => return Err(BuildError::new(error, value, allocator)),
        };
        // SAFETY: Successful reservation provides one aligned, writable
        // slot (or a logical ZST slot); the prefix is still empty.
        unsafe { owner.raw.as_mut_ptr().write(value) };
        owner.len = 1;
        Ok(owner)
    }

    /// Number of live elements.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether there are no live elements.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Number of slots, or `usize::MAX` for a zero-sized type.
    #[inline(always)]
    pub const fn usable_capacity(&self) -> usize {
        self.raw.capacity()
    }

    /// The endpoint that owns this storage.
    pub const fn allocator(&self) -> &A {
        self.raw.allocator()
    }

    /// Views exactly the live prefix.
    #[inline]
    pub fn as_slice(&self) -> &[T] {
        // SAFETY: Storage supplies an aligned non-null base, including for ZSTs.
        // Only the prefix is live, fits its layout, and remains shared until this borrow ends.
        unsafe { slice::from_raw_parts(self.raw.as_ptr(), self.len) }
    }

    /// Mutably borrows exactly the live prefix.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: As above; the exclusive borrow also prevents competing access or resize.
        unsafe { slice::from_raw_parts_mut(self.raw.as_mut_ptr(), self.len) }
    }

    /// Preserves the entire prefix. Failure, including a capacity below the
    /// current length, leaves all values, the exact request and address intact.
    pub fn try_set_capacity(&mut self, capacity: usize) -> Result<(), ReserveError> {
        // SAFETY: No tail can be borrowed. Retired/forgotten slots are not live.
        // This is the sole owner and self.len covers every remaining value.
        unsafe { self.raw.try_set_capacity(capacity, self.len) }
    }

    /// The complete current request; absent for ZSTs and unallocated storage.
    pub const fn allocation_request(&self) -> Option<AllocRequest> {
        self.raw.allocation_request()
    }

    /// The exact requested byte count, distinct from initialized and accessible bytes.
    pub const fn requested_bytes(&self) -> usize {
        self.raw.requested_bytes()
    }

    /// Complete elements in the actual layout. Zero when no bytes were requested.
    pub const fn requested_capacity(&self) -> usize {
        self.raw.requested_capacity()
    }

    /// Authorized bytes, including an incomplete trailing element but not structural padding beyond the grant.
    pub const fn granted_bytes(&self) -> usize {
        self.raw.granted_bytes()
    }

    /// Complete slots not owned by the initialized prefix.
    pub const fn spare_capacity(&self) -> usize {
        self.usable_capacity() - self.len
    }

    /// Reissues the specified minimum and ceiling, preserving the complete live prefix.
    pub fn try_set_capacity_with(
        &mut self,
        capacity: usize,
        grant: GrantPolicy,
    ) -> Result<(), ReserveError> {
        // SAFETY: This owner has exclusive access to exactly this live prefix.
        unsafe { self.raw.try_set_capacity_with(capacity, self.len, grant) }
    }

    /// Adopts a persistent issuance cap without changing the underlying receipt or domain.
    /// Refuses extended records, even when none of the excess currently contains a value.
    pub fn try_into_exact_only(self) -> Result<Prefix<T, ExactOnly<A>>, Self> {
        let (raw, len) = self.into_parts();
        match raw.try_into_exact_only() {
            Ok(raw) => Ok(Prefix { raw, len }),
            Err(raw) => Err(Self { raw, len }),
        }
    }

    /// Appends without growing, or returns the original value if full.
    #[inline(always)]
    pub fn try_push_reserved(&mut self, value: T) -> Result<(), T> {
        let Some(base) = self.raw.append_base(self.len) else {
            return Err(value);
        };
        // SAFETY: The next slot is writable, aligned and outside the live
        // prefix. Even a ZST write transfers ownership of one logical value.
        unsafe { base.add(self.len).write(value) };
        self.len += 1;
        Ok(())
    }

    /// Removes the last value, if any.
    #[inline]
    pub fn pop(&mut self) -> Option<T> {
        self.len = self.len.checked_sub(1)?;
        // SAFETY: The last initialized slot was just excluded from the prefix.
        Some(unsafe { self.raw.as_mut_ptr().add(self.len).read() })
    }

    /// Retires values in reverse order, leaving a valid prefix on unwind.
    pub fn truncate(&mut self, len: usize) {
        while self.len > len {
            self.len -= 1;
            // SAFETY: Retirement precedes Drop; even a panic cannot retry the slot.
            unsafe { self.raw.as_mut_ptr().add(self.len).drop_in_place() };
        }
    }

    /// Inserts without growing. Invalid index or insufficient space returns the input.
    pub fn insert_reserved(&mut self, index: usize, value: T) -> Result<(), T> {
        if index > self.len || self.len == self.usable_capacity() {
            return Err(value);
        }
        let next = self.len + 1;
        let base = self.raw.as_mut_ptr();
        // SAFETY: The suffix is initialized, the checked end fits and copy
        // permits overlap. Overwrite the hole without dropping a moved value.
        unsafe {
            copy(base.add(index), base.add(index + 1), self.len - index);
            base.add(index).write(value);
        }
        self.len = next;
        Ok(())
    }

    /// Inserts a copy without growing; returns false without mutation on bad bounds.
    pub fn insert_copy_reserved(&mut self, index: usize, values: &[T]) -> bool
    where
        T: Copy,
    {
        if index > self.len || values.len() > self.usable_capacity() - self.len {
            return false;
        }
        let next = self.len + values.len();
        if size_of::<T>() != 0 && !values.is_empty() {
            let base = self.raw.as_mut_ptr();
            // SAFETY: Both destination spans fit. The suffix may overlap
            // its old location; the borrowed Copy input cannot alias this storage.
            unsafe {
                copy(
                    base.add(index),
                    base.add(index + values.len()),
                    self.len - index,
                );
                copy_nonoverlapping(values.as_ptr(), base.add(index), values.len());
            }
        }
        self.len = next;
        true
    }

    /// Removes one value in order, or returns None for an invalid index.
    pub fn remove(&mut self, index: usize) -> Option<T> {
        if index >= self.len {
            return None;
        }
        let last = self.len - 1;
        let base = self.raw.as_mut_ptr();
        // SAFETY: The indexed slot is live. Move the suffix over the hole
        // without a callback; only the shortened prefix remains live.
        let value = unsafe {
            let value = base.add(index).read();
            copy(base.add(index + 1), base.add(index), last - index);
            value
        };
        self.len = last;
        Some(value)
    }

    /// Removes by exchanging with the last value, or None for an invalid index.
    pub fn swap_remove(&mut self, index: usize) -> Option<T> {
        if index >= self.len {
            return None;
        }
        let last = self.len - 1;
        self.as_mut_slice().swap(index, last);
        self.pop()
    }

    /// Exchanges a range with the other prefix, keeping each original
    /// allocator and block. Invalid bounds or insufficient capacity return
    /// false before either prefix is modified.
    pub fn exchange_reserved<B: Release>(
        &mut self,
        range: Range<usize>,
        other: &mut Prefix<T, B>,
    ) -> bool {
        if range.start > range.end || range.end > self.len {
            return false;
        }
        let removed = range.end - range.start;
        let added = other.len;
        if removed > other.usable_capacity()
            || added > self.usable_capacity() - (self.len - removed)
        {
            return false;
        }
        let next = self.len - removed + added;
        if size_of::<T>() != 0 {
            let suffix = self.len - range.end;
            let end = range.start + added;
            let dst = self.raw.as_mut_ptr();
            let src = other.raw.as_mut_ptr();
            // SAFETY: Both disjoint live buffers fit their checked final
            // lengths. Swap common items first. Make room before bringing
            // in excess items, or evacuate them before closing the gap.
            // Only the suffix shift may overlap. No user code or fallible
            // operation before both stale ranges are retired below.
            unsafe {
                swap_nonoverlapping(dst.add(range.start), src, removed.min(added));
                if added > removed {
                    copy(dst.add(range.end), dst.add(end), suffix);
                    copy_nonoverlapping(src.add(removed), dst.add(range.end), added - removed);
                } else if removed > added {
                    copy_nonoverlapping(dst.add(end), src.add(added), removed - added);
                    copy(dst.add(range.end), dst.add(end), suffix);
                }
            }
        }
        self.len = next;
        other.len = removed;
        true
    }

    /// Detaches the suffix beginning at start, or returns None for start > len.
    pub fn take_tail(&mut self, start: usize) -> Option<Tail<'_, T, A>> {
        if start > self.len {
            return None;
        }
        let live = start..self.len;
        self.len = start;
        Some(Tail {
            raw: &mut self.raw,
            live,
        })
    }

    /// Transfers all values and the storage into a consuming iterator.
    pub fn into_remainder(self) -> Remainder<T, A> {
        let (raw, len) = self.into_parts();
        Remainder { raw, live: 0..len }
    }

    fn into_parts(self) -> (RawBuffer<T, A>, usize) {
        let owner = ManuallyDrop::new(self);
        // SAFETY: Drop is suppressed. Move the field once, retaining all ownership in the pair.
        unsafe { (read(&owner.raw), owner.len) }
    }
}

impl<T, A: Release> Prefix<T, ExactOnly<A>> {
    /// Removes the stateless issuance cap, moving the actual endpoint and sole current slot.
    pub fn into_unrestricted(self) -> Prefix<T, A> {
        let (raw, len) = self.into_parts();
        Prefix {
            raw: raw.into_unrestricted(),
            len,
        }
    }
}

impl<T, A: Release> Drop for Prefix<T, A> {
    fn drop(&mut self) {
        self.truncate(0);
    }
}

impl<T, A: Release> Iterator for Tail<'_, T, A> {
    type Item = T;

    #[inline]
    fn next(&mut self) -> Option<T> {
        let index = self.live.next()?;
        // SAFETY: Only the iterator had access to the initialized slot. The
        // range has already excluded it, including for a logical ZST.
        Some(unsafe { self.raw.as_mut_ptr().add(index).read() })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.live.size_hint()
    }
}

impl<T, A: Release> DoubleEndedIterator for Tail<'_, T, A> {
    #[inline]
    fn next_back(&mut self) -> Option<T> {
        let index = self.live.next_back()?;
        // SAFETY: The back cursor retired this live slot before the move.
        Some(unsafe { self.raw.as_mut_ptr().add(index).read() })
    }
}

impl<T, A: Release> ExactSizeIterator for Tail<'_, T, A> {}

impl<T, A: Release> FusedIterator for Tail<'_, T, A> {}

impl<T, A: Release> Drop for Tail<'_, T, A> {
    fn drop(&mut self) {
        for index in self.live.by_ref() {
            // SAFETY: Advance before invoking Drop; unwind cannot retry this
            // slot. No access to already yielded items or a surviving prefix.
            unsafe { self.raw.as_mut_ptr().add(index).drop_in_place() };
        }
    }
}

impl<T, A: Release> Iterator for Remainder<T, A> {
    type Item = T;

    #[inline]
    fn next(&mut self) -> Option<T> {
        let index = self.live.next()?;
        // SAFETY: Only the iterator had access to the initialized slot. The
        // range has already excluded it, including for a logical ZST.
        Some(unsafe { self.raw.as_mut_ptr().add(index).read() })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.live.size_hint()
    }
}

impl<T, A: Release> DoubleEndedIterator for Remainder<T, A> {
    #[inline]
    fn next_back(&mut self) -> Option<T> {
        let index = self.live.next_back()?;
        // SAFETY: The back cursor retired this live slot before the move.
        Some(unsafe { self.raw.as_mut_ptr().add(index).read() })
    }
}

impl<T, A: Release> ExactSizeIterator for Remainder<T, A> {}

impl<T, A: Release> FusedIterator for Remainder<T, A> {}

impl<T, A: Release> Drop for Remainder<T, A> {
    fn drop(&mut self) {
        for index in self.live.by_ref() {
            // SAFETY: Advance before invoking Drop; unwind cannot retry this
            // slot. No access to already yielded items or a surviving prefix.
            unsafe { self.raw.as_mut_ptr().add(index).drop_in_place() };
        }
    }
}
