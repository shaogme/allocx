use core::{
    alloc::{AllocError, Allocator, Layout},
    ptr::NonNull,
};

use allocx_core::{
    AllocError as AxError, AllocGoal, AllocRequest, LiveBlock, Release, ResizeRange,
};

use crate::tickets::{Reservation, Tickets};

/// A complete allocx endpoint certified for Rust's no-unwind allocator operations.
/// This does not make the endpoint thread-safe or change its accounting domain.
pub struct StdOps<E> {
    endpoint: E,
}

enum Exposure {
    Exact,
    Bounded(usize),
}

/// A single-thread bridge root with caller-owned storage for N simultaneous
/// nonzero live or in-flight records. Exhausting the table rejects allocation
/// before calling the endpoint; resize reuses the checked-out slot.
///
/// This root holds the full endpoint, not a replacement route. Dropping it
/// does not iterate the records or call release on forgotten owners. The
/// lifetime of live storage after the root is dropped is not guaranteed.
pub struct LocalStdBridge<E, const N: usize> {
    endpoint: StdOps<E>,
    exposure: Exposure,
    tickets: Tickets<N>,
}

/// One borrowing Rust `Allocator` view. Views from the same bridge root are
/// equivalent. Independent roots cannot redeem those views' records, even
/// when they wrap the same underlying allocator.
pub struct StdView<'a, E, const N: usize> {
    root: &'a LocalStdBridge<E, N>,
}

impl<E: Release> StdOps<E> {
    /// Admits one complete endpoint, including all wrappers, for standard
    /// allocator calls.
    ///
    /// # Safety
    /// The endpoint's `try_allocate`, `try_allocate_zeroed`, `try_resize`, and valid `release`
    /// must not unwind for any request or in any supported call context,
    /// including fault paths, forwarding code and all callbacks. The
    /// bridge itself never assumes `UnwindSafe` implies this guarantee.
    /// Any alias of the endpoint must preserve its domain and live records.
    ///
    /// ```compile_fail,E0133
    /// use allocx_core::Release;
    /// use allocx_interop::StdOps;
    /// fn cannot_certify<E: Release>(endpoint: E) {
    ///     let _ = StdOps::certify(endpoint);
    /// }
    /// ```
    pub const unsafe fn certify(endpoint: E) -> Self {
        Self { endpoint }
    }
}

impl Exposure {
    fn goal(&self, layout: Layout) -> Result<AllocGoal, AxError> {
        let request = AllocRequest::try_new(layout).map_err(|_| AxError::unsupported_layout())?;
        match self {
            Self::Exact => Ok(request.exact()),
            Self::Bounded(max_bytes) => request
                .with_ceiling((*max_bytes).min(isize::MAX as usize & !(layout.align() - 1)))
                .map_err(|_| AxError::unsupported_layout()),
        }
    }
}

impl<E: Release, const N: usize> LocalStdBridge<E, N> {
    /// Requests and publishes exactly the standard layout for each nonzero block.
    pub const fn exact(endpoint: StdOps<E>) -> Self {
        Self {
            endpoint,
            exposure: Exposure::Exact,
            tickets: Tickets::new(),
        }
    }

    /// Caps the total size published for each allocation. A request above
    /// the cap is rejected; a fitting layout can still use any byte count
    /// up to the actual returned length with the original alignment.
    pub const fn bounded(endpoint: StdOps<E>, max_bytes: usize) -> Self {
        Self {
            endpoint,
            exposure: Exposure::Bounded(max_bytes),
            tickets: Tickets::new(),
        }
    }

    /// Borrows this root without cloning its endpoint. The view's own drop
    /// runs no allocator or user code.
    ///
    /// ```compile_fail,E0277
    /// use allocx_core::Release;
    /// use allocx_interop::LocalStdBridge;
    /// fn needs_sync(_: impl Sync) {}
    /// fn local<E: Release + Sync>(root: &LocalStdBridge<E, 8>) {
    ///     needs_sync(root.allocator());
    /// }
    /// ```
    pub const fn allocator(&self) -> StdView<'_, E, N> {
        StdView { root: self }
    }

    /// Returns the same endpoint only if every slot is vacant. On refusal
    /// the root and all records are returned unchanged.
    ///
    /// ```compile_fail,E0505
    /// use allocx_core::Release;
    /// use allocx_interop::LocalStdBridge;
    /// fn cannot_unbind<E: Release>(root: LocalStdBridge<E, 1>) {
    ///     let b = Box::new_in(5u8, root.allocator());
    ///     let _ = root.try_unbind();
    ///     drop(b);
    /// }
    /// ```
    pub fn try_unbind(self) -> Result<E, Self> {
        if self.tickets.is_empty() {
            Ok(self.endpoint.endpoint)
        } else {
            Err(self)
        }
    }
}

impl<E: Release, const N: usize> StdView<'_, E, N> {
    fn allocate_block(&self, layout: Layout, zeroed: bool) -> Result<NonNull<[u8]>, AxError> {
        if layout.size() == 0 {
            return Ok(NonNull::slice_from_raw_parts(layout.dangling_ptr(), 0));
        }
        let goal = self.root.exposure.goal(layout)?;
        let reservation = self.root.tickets.reserve()?;
        let endpoint = &self.root.endpoint.endpoint;
        let current = if zeroed {
            endpoint.try_allocate_zeroed(goal)?
        } else {
            endpoint.try_allocate(goal)?
        };
        Ok(Self::publish(reservation, current))
    }

    fn publish(reservation: Reservation<'_>, record: LiveBlock) -> NonNull<[u8]> {
        let memory = NonNull::slice_from_raw_parts(record.pointer(), record.granted_len());
        reservation.publish(record);
        memory
    }

    unsafe fn resize(
        &self,
        pointer: NonNull<u8>,
        old: Layout,
        new: Layout,
        zeroed: bool,
    ) -> Result<NonNull<[u8]>, AllocError> {
        if old.size() == 0 {
            return self.allocate_block(new, zeroed).map_err(|_| AllocError);
        }
        if new.size() == 0 {
            let result = NonNull::slice_from_raw_parts(new.dangling_ptr(), 0);
            // SAFETY: The caller transfers the current block and old fitting layout.
            unsafe { self.deallocate(pointer, old) };
            return Ok(result);
        }

        let goal = self.root.exposure.goal(new).map_err(|_| AllocError)?;
        let (reservation, mut current) =
            self.root.tickets.checkout(pointer, old).ok_or(AllocError)?;
        let ranges = [ResizeRange {
            source_offset: 0,
            destination_offset: 0,
            len: old.size().min(new.size()),
        }];
        // SAFETY: The standard caller exclusively relinquishes this live
        // block, with fitting old layout. The record and complete endpoint
        // are unchanged; the prefix fits old grant and new exact request.
        let result = unsafe {
            self.root
                .endpoint
                .endpoint
                .try_resize(&mut current, goal, &ranges)
        };
        if result.is_err() {
            reservation.publish(current);
            return Err(AllocError);
        }
        if zeroed && old.size() < current.granted_len() {
            // SAFETY: The new private record is not yet published. grow_zeroed
            // preserves the old fitting layout and initializes the full new suffix.
            unsafe {
                current
                    .pointer()
                    .as_ptr()
                    .add(old.size())
                    .write_bytes(0, current.granted_len() - old.size())
            };
        }
        Ok(Self::publish(reservation, current))
    }
}

// SAFETY: StdOps guarantees no unwind in the underlying operations, and
// this view has no drop glue. The table owns exactly one complete receipt
// per live nonzero allocation; all equivalent views borrow the same root.
// Only the authorized extent is exposed, with full engine provenance.
unsafe impl<E: Release, const N: usize> Allocator for StdView<'_, E, N> {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.allocate_block(layout, false).map_err(|_| AllocError)
    }

    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.allocate_block(layout, true).map_err(|_| AllocError)
    }

    unsafe fn deallocate(&self, pointer: NonNull<u8>, layout: Layout) {
        if layout.size() == 0 {
            return;
        }
        // SAFETY: A valid nonzero deallocation has exactly one active
        // record in this root. The caller must not pass an old generation,
        // unrelated pointer, wrong root or non-fitting layout.
        let (_reservation, current) = unsafe {
            self.root
                .tickets
                .checkout(pointer, layout)
                .unwrap_unchecked()
        };
        // SAFETY: The untouched unique record returns to its emitting endpoint.
        unsafe { self.root.endpoint.endpoint.release(current) };
    }

    unsafe fn grow(
        &self,
        pointer: NonNull<u8>,
        old: Layout,
        new: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        // SAFETY: The caller transfers a live block and a fitting old layout.
        unsafe { self.resize(pointer, old, new, false) }
    }

    unsafe fn grow_zeroed(
        &self,
        pointer: NonNull<u8>,
        old: Layout,
        new: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        // SAFETY: The standard caller guarantees new.size() >= old.size().
        unsafe { self.resize(pointer, old, new, true) }
    }

    unsafe fn shrink(
        &self,
        pointer: NonNull<u8>,
        old: Layout,
        new: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        // SAFETY: The caller transfers a live block and a fitting old layout.
        unsafe { self.resize(pointer, old, new, false) }
    }
}
