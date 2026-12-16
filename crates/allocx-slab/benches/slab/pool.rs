//! Both APIs issue the same exact pages from equally aligned private pools.

use std::{alloc::Layout, cell::Cell, ptr::NonNull};

use allocx_bench::HostSystem;
use allocx_core::{AllocError, AllocRequest, Allocate, Inspect, InspectOutput, Release};
use allocx_slab::{CloseOutcome, SlabOptions};
use allocx_source::{Extent, ExtentSource, SourceError};

pub(super) const LIMIT: usize = 32;
pub(super) const PAGE: usize = 4096;

pub(super) struct Pool {
    base: NonNull<u8>,
    backing: AllocRequest,
    page: usize,
    allowed: u64,
    used: Cell<u64>,
}

impl Pool {
    pub(super) const fn options(size: usize, align: usize, page: usize) -> SlabOptions {
        SlabOptions {
            slot_size: size,
            slot_align: align,
            slab_size: page,
        }
    }

    pub(super) fn request(size: usize, align: usize) -> AllocRequest {
        AllocRequest::try_new(Layout::from_size_align(size, align).expect("valid geometry"))
            .expect("nonempty request")
    }

    pub(super) fn mix(hash: u64, value: usize) -> u64 {
        hash.rotate_left(11).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ value as u64
    }

    pub(super) fn live(slab: &impl Inspect, bytes: usize) -> usize {
        let mut nodes = [None];
        let mut counters = [None];
        let mut output = InspectOutput::new(&mut nodes, &mut counters).expect("one slab node");
        output.capture(slab);
        let stats = output.nodes()[0].as_ref().expect("recorded slab").stats();
        assert_eq!(stats.retained_bytes(), Some(bytes));
        stats.live_blocks().expect("exact live count")
    }

    pub(super) fn new(page: usize, count: usize) -> Self {
        assert!((1..=LIMIT).contains(&count) && page.is_power_of_two());
        let size = page.checked_mul(count).expect("small page pool");
        // Matching low address bits keep the Patricia shape independent of ASLR.
        let backing = Self::request(size, size.next_power_of_two());
        Self {
            base: HostSystem.try_allocate(backing).expect("aligned pool"),
            backing,
            page,
            allowed: (1u64 << count) - 1,
            used: Cell::new(0),
        }
    }

    pub(super) fn start(&self) -> usize {
        self.base.addr().get()
    }

    pub(super) fn close<M, A>(outcome: CloseOutcome<(Pool, M), A>) -> M {
        let CloseOutcome::Released((pool, policy)) = outcome else {
            panic!("cannot close idle slab")
        };
        assert_eq!(pool.used.get(), 0, "every page returned");
        policy
    }

    fn give_back(&self, ptr: NonNull<u8>) {
        let i = (ptr.addr().get() - self.start()) / self.page;
        self.used.set(self.used.get() & !(1 << i));
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        // SAFETY: Pool alone owns this exact System block. Neither API can
        // issue a range whose lifetime extends past the owning pool.
        unsafe { HostSystem.release(self.base, self.backing) };
    }
}

// SAFETY: A bit represents one disjoint, stable, page-aligned region of a
// live System block. No callback or concurrent mutation can duplicate it.
unsafe impl Allocate for Pool {
    fn try_allocate(&self, req: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        if req.layout().size() != self.page || req.layout().align() != self.page {
            return Err(AllocError::unsupported_layout());
        }
        let free = self.allowed & !self.used.get();
        if free == 0 {
            return Err(AllocError::exhausted());
        }
        let index = free.trailing_zeros() as usize;
        self.used.set(self.used.get() | (1 << index));
        // SAFETY: Only positions with an entire page inside backing are allowed.
        Ok(unsafe { self.base.add(index * self.page) })
    }
}

// SAFETY: The caller supplies an original, unique page. Its address gives a
// bounded index, and clearing that one bit cannot disturb other owners.
unsafe impl Release for Pool {
    unsafe fn release(&self, ptr: NonNull<u8>, _: AllocRequest) {
        self.give_back(ptr);
    }
}

// SAFETY: Both endpoints share a single occupancy mask; a page cannot be
// reissued until its matching release. A whole extent here has no extra tail.
unsafe impl ExtentSource for Pool {
    fn try_acquire(&mut self, req: AllocRequest) -> Result<Extent, SourceError> {
        let ptr = self.try_allocate(req).map_err(|error| {
            if error == AllocError::exhausted() {
                SourceError::Exhausted
            } else {
                SourceError::Unsupported
            }
        })?;
        // SAFETY: The original page covers the exact nonempty, aligned layout.
        unsafe { Extent::from_raw_parts(ptr, self.page, self.page) }.map_err(|_| {
            self.give_back(ptr);
            SourceError::CorruptState
        })
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        self.give_back(extent.base());
    }
}
