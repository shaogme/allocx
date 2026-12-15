//! A source that lends aligned extents from caller-owned uninitialized byte storage.
//! The caller retains the backing storage and may reclaim it after all leases are returned.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{marker::PhantomData, mem::MaybeUninit, ptr::NonNull};

use allocx_core::AllocRequest;
use allocx_source::{BoundedExtentSource, Extent, ExtentSource, SourceError};

struct Lease {
    base: NonNull<u8>,
    len: usize,
    align: usize,
}

/// An extent source that lends one exclusive caller-owned byte slice at a time.
pub struct BufferSource<'buf> {
    base: NonNull<MaybeUninit<u8>>,
    len: usize,
    lease: Option<Lease>,
    marker: PhantomData<&'buf mut [MaybeUninit<u8>]>,
}

impl<'buf> BufferSource<'buf> {
    /// Creates a source over caller-provided storage without allocating.
    pub fn new(bytes: &'buf mut [MaybeUninit<u8>]) -> Self {
        let len = bytes.len();
        let base = NonNull::new(bytes.as_mut_ptr()).unwrap_or_else(NonNull::dangling);
        Self {
            base,
            len,
            lease: None,
            marker: PhantomData,
        }
    }

    /// Returns the number of bytes supplied by the caller.
    pub fn capacity(&self) -> usize {
        self.len
    }

    /// Reports whether the slice is currently lent as an extent.
    pub fn is_leased(&self) -> bool {
        self.lease.is_some()
    }

    fn available_range(&self, request: AllocRequest) -> Result<Lease, SourceError> {
        if self.lease.is_some() {
            return Err(SourceError::Exhausted);
        }
        if self.len == 0 {
            return Err(SourceError::Exhausted);
        }

        let align = request.layout().align();
        let original = self.base.cast::<u8>().as_ptr();
        let offset = original.align_offset(align);
        if offset == usize::MAX || offset > self.len {
            return Err(SourceError::Exhausted);
        }
        let available = self.len - offset;
        if available < request.layout().size() {
            return Err(SourceError::Exhausted);
        }

        // SAFETY: The raw base retains provenance from the uniquely borrowed slice. `offset` lies
        // within that range, and the request fits after it at the required alignment (C1–C3,
        // C7, C11).
        let base = unsafe { NonNull::new_unchecked(original.add(offset)) };
        Ok(Lease {
            base,
            len: available,
            align,
        })
    }

    fn acquire_range(&mut self, request: AllocRequest) -> Result<Extent, SourceError> {
        let lease = self.available_range(request)?;
        // SAFETY: The lifetime marker keeps the exclusive slice borrow active and the raw base
        // remains stable for `'buf`; the range is non-empty and the selected base meets the alignment.
        let extent = unsafe { Extent::from_raw_parts(lease.base, lease.len, lease.align) }
            .map_err(|_| SourceError::Exhausted)?;
        self.lease = Some(lease);
        Ok(extent)
    }

    fn matches_lease(&self, extent: &Extent) -> bool {
        self.lease.as_ref().is_some_and(|lease| {
            lease.base == extent.base()
                && lease.len == extent.len()
                && lease.align == extent.align()
        })
    }
}

// SAFETY: Moving the source moves the unique `'buf` borrow and its raw pointer together; no other
// safe access can use the borrowed bytes while this source is live (C1–C3, C7, C11).
unsafe impl Send for BufferSource<'_> {}

// SAFETY: Shared access only reads the extent length and lease metadata. Acquiring or returning an
// extent requires `&mut self`, so shared references cannot write the borrowed bytes (C1–C3, C7, C11).
unsafe impl Sync for BufferSource<'_> {}

// SAFETY: The exclusive mutable slice borrow remains alive in `self`; one recorded lease prevents
// duplicate lending, and every issued extent is bounded by that slice (C1–C4, C7, C10–C11).
unsafe impl ExtentSource for BufferSource<'_> {
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError> {
        self.acquire_range(request)
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        if self.matches_lease(&extent) {
            self.lease = None;
        }
    }
}

// SAFETY: The exact same pure range calculation drives the grant and the
// bound. The exclusive borrow keeps the original slice and lease unchanged.
unsafe impl BoundedExtentSource for BufferSource<'_> {
    fn max_extent_len(&self, request: AllocRequest) -> Result<usize, SourceError> {
        self.available_range(request).map(|lease| lease.len)
    }
}
