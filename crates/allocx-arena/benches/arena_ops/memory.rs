//! Test-only storage. Every resize preserves all initialized bytes of its old block.
use std::{alloc::Layout, hint::black_box, mem::MaybeUninit, ptr::NonNull, slice::from_raw_parts};

use allocx_arena::{Arena, TailPolicy};
use allocx_buffer::BufferSource;
use allocx_core::{AllocRequest, Release, ResizeRange};
use allocx_source::{Extent, ExtentSource, SourceError};

pub(super) const STEP: usize = 8;
pub(super) const CHUNK: usize = 64;
pub(super) const LEASE: usize = 2 * CHUNK;
pub(super) const COUNT: usize = 3;

fn request(bytes: usize) -> AllocRequest {
    let layout = Layout::from_size_align(bytes, 1).expect("bounded trajectory");
    AllocRequest::try_new(layout).expect("nonempty byte block")
}

pub(super) struct Linear(Vec<MaybeUninit<u8>>);

impl Linear {
    pub(super) fn new(bytes: usize) -> Self {
        Self(vec![MaybeUninit::uninit(); bytes])
    }

    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

    pub(super) fn arena<P: TailPolicy>(&mut self, policy: P) -> Arena<BufferSource<'_>, P> {
        let grant = request(self.len());
        let source = BufferSource::new(black_box(&mut self.0));
        Arena::try_new_in(source, grant, policy)
            .ok()
            .expect("lease")
    }
}

/// RAII owner tied to the endpoint. In the negative case forgetting this
/// owner is intentional: no subsequent code can recover or reuse its pointer.
pub(super) struct Block<'a, A: Release> {
    owner: &'a A,
    pointer: NonNull<u8>,
    layout: AllocRequest,
    tag: u8,
}

impl<'a, A: Release> Block<'a, A> {
    pub(super) fn new(owner: &'a A, size: usize, tag: u8) -> Self {
        let layout = request(size);
        let pointer = owner.try_allocate(layout).expect("sized fixture");
        // SAFETY: We exclusively own the whole block, with no outstanding views.
        unsafe { pointer.as_ptr().write_bytes(tag, size) };
        Self {
            owner,
            pointer,
            layout,
            tag,
        }
    }

    pub(super) fn address(&self) -> usize {
        self.pointer.addr().get()
    }

    pub(super) fn grow(&mut self) -> bool {
        let size = self.layout.layout().size();
        let next = request(size + STEP);
        let prefix = ResizeRange {
            source_offset: 0,
            destination_offset: 0,
            len: size,
        };
        let before = self.address();
        // SAFETY: Exact original domain and request. The entire initialized
        // prefix fits both requests and there are no outstanding views.
        let pointer = unsafe {
            self.owner
                .try_resize(self.pointer, self.layout, next, &[prefix])
        }
        .expect("fixture fits even without tail reuse");
        self.pointer = pointer;
        self.layout = next;
        let marker = self.tag.wrapping_add((size / STEP) as u8);
        // SAFETY: The newly added suffix is within the successful resize.
        unsafe { pointer.as_ptr().add(size).write_bytes(marker, STEP) };
        self.address() != before
    }

    pub(super) fn witness<const CHECK: bool>(&self, growing: bool) -> u64 {
        // SAFETY: Every byte was initialized by construction or growth; this
        // view cannot escape this method or span another resize/release.
        let bytes = unsafe {
            from_raw_parts(
                black_box(self.pointer.as_ptr()),
                self.layout.layout().size(),
            )
        };
        if CHECK {
            for (offset, &byte) in bytes.iter().enumerate() {
                let step = if growing { offset / STEP } else { 0 };
                assert_eq!(byte, self.tag.wrapping_add(step as u8));
            }
        }
        u64::from(bytes[0]) << 8 | u64::from(bytes[bytes.len() - 1])
    }
}

impl<A: Release> Drop for Block<'_, A> {
    fn drop(&mut self) {
        // SAFETY: Unique block with its current exact request and original domain.
        unsafe { self.owner.release(self.pointer, self.layout) };
    }
}

/// Oversized grants distinguish managed capacity from actual retained leases.
pub(super) struct Pool<'a> {
    base: usize,
    slots: [BufferSource<'a>; COUNT],
}

#[repr(align(128))]
pub(super) struct Backing([[MaybeUninit<u8>; LEASE]; COUNT]);

impl Backing {
    pub(super) fn empty() -> Self {
        Self([[MaybeUninit::uninit(); LEASE]; COUNT])
    }

    pub(super) fn source(&mut self) -> Pool<'_> {
        let base = self.0.as_ptr().addr();
        Pool {
            base,
            slots: self.0.each_mut().map(|bytes| BufferSource::new(bytes)),
        }
    }
}

// SAFETY: Each stable, aligned, disjoint slice is lent exclusively by one
// BufferSource. Its base identifies the originating slot, not arena order.
unsafe impl ExtentSource for Pool<'_> {
    fn try_acquire(&mut self, req: AllocRequest) -> Result<Extent, SourceError> {
        let slot = self
            .slots
            .iter_mut()
            .find(|s| !s.is_leased())
            .ok_or(SourceError::Exhausted)?;
        slot.try_acquire(req)
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        let slot = (extent.base().addr().get() - self.base) / LEASE;
        // SAFETY: By the source contract this is the exact unreturned grant
        // issued by this slot. Its aligned base was never advanced.
        unsafe { self.slots[slot].release_extent(extent) };
    }
}
