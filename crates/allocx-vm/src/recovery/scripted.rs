//! Backend with deterministic per-call failure evidence.
extern crate std;

use core::{
    alloc::Layout,
    ops::Range,
    ptr::NonNull,
    sync::atomic::{
        AtomicBool, AtomicUsize,
        Ordering::{Acquire, Relaxed, Release},
    },
};
use std::{
    alloc::{alloc, dealloc},
    sync::Mutex,
    vec::Vec,
};

use crate::{
    VmPlacement, VmPlacementError, VmPlacementKind, VmPlacementQueryError,
    hosted::backend::{BatchResult, ReleaseResult, ReserveFailure, VmBackend},
};

#[derive(Default)]
struct Script {
    calls: Vec<(bool, Range<usize>)>,
    fail: Option<(usize, BatchResult)>,
}

pub(super) struct Mock {
    size: usize,
    script: Mutex<Script>,
    reserves: AtomicUsize,
    releases: AtomicUsize,
    address: AtomicUsize,
    offset: AtomicUsize,
    misalign: AtomicBool,
    lose: AtomicBool,
    retain: AtomicBool,
    deny: AtomicBool,
}

impl Mock {
    pub(super) fn new(size: usize) -> Self {
        Self {
            size,
            script: Mutex::default(),
            reserves: AtomicUsize::default(),
            releases: AtomicUsize::default(),
            address: AtomicUsize::default(),
            offset: AtomicUsize::default(),
            misalign: AtomicBool::default(),
            lose: AtomicBool::default(),
            retain: AtomicBool::default(),
            deny: AtomicBool::default(),
        }
    }

    fn geometry(&self, len: usize) -> Layout {
        Layout::from_size_align(len + 8 * self.size, 8 * self.size).expect("geometry")
    }

    fn transition(
        &self,
        ptr: NonNull<u8>,
        length: usize,
        pages: usize,
        commit: bool,
    ) -> BatchResult {
        let offset = ptr.addr().get() - self.address.load(Relaxed);
        assert_eq!(offset % self.size, 0);
        assert!(pages != 0);
        assert_eq!(length, self.size * pages);
        let first = offset / self.size;
        let mut s = self.script.lock().expect("script");
        let i = s.calls.len();
        s.calls.push((commit, first..first + pages));
        if let Some((n, result)) = s.fail
            && i == n
        {
            return result;
        }
        BatchResult::Complete
    }

    pub(super) fn calls(&self) -> Vec<(bool, Range<usize>)> {
        self.script.lock().expect("script").calls.clone()
    }

    pub(super) fn fail(&self, call: usize, confirmed: usize, uncertain: usize) {
        let mut s = self.script.lock().expect("script");
        s.fail = Some((
            s.calls.len() + call,
            BatchResult::Failed {
                confirmed,
                uncertain,
            },
        ));
    }

    pub(super) fn retain_next_release(&self) {
        self.retain.store(true, Relaxed);
    }

    pub(super) fn deny_next_reserve(&self) {
        self.deny.store(true, Relaxed);
    }

    pub(super) fn misalign_next_reserve(&self) {
        self.misalign.store(true, Relaxed);
    }

    pub(super) fn lose_next_release(&self) {
        self.lose.store(true, Relaxed);
    }

    pub(super) const fn page_bytes(&self) -> usize {
        self.size
    }

    pub(super) fn reserve_count(&self) -> usize {
        self.reserves.load(Relaxed)
    }

    pub(super) fn release_count(&self) -> usize {
        self.releases.load(Relaxed)
    }

    pub(super) fn address(&self) -> usize {
        self.address.load(Relaxed)
    }
}

// SAFETY: A single test owner has a fresh allocation with exactly matching
// deallocation. Scripted uncertainty never makes an invalid pointer available.
unsafe impl VmBackend for Mock {
    fn page_size(&self) -> Option<usize> {
        Some(self.size)
    }

    fn reserve(&self, len: usize) -> Result<NonNull<u8>, ReserveFailure> {
        let n = self.reserves.fetch_add(1, Relaxed);
        if self.deny.swap(false, Relaxed) {
            return Err(ReserveFailure::Denied);
        }
        if self
            .address
            .compare_exchange(0, usize::MAX, Acquire, Relaxed)
            .is_err()
        {
            return Err(ReserveFailure::Denied);
        }
        let offset =
            n.wrapping_add(1) % 8 * self.size + usize::from(self.misalign.swap(false, Relaxed));
        // SAFETY: The planned nonempty range has at least this much phase padding.
        let Some(raw) = NonNull::new(unsafe { alloc(self.geometry(len)) }) else {
            self.address.store(0, Release);
            return Err(ReserveFailure::Denied);
        };
        self.offset.store(offset, Relaxed);
        // SAFETY: Offset is strictly smaller than the allocated prefix allowance.
        let ptr = unsafe { raw.add(offset) };
        self.address.store(ptr.addr().get(), Release);
        Ok(ptr)
    }

    unsafe fn commit(&self, ptr: NonNull<u8>, length: usize, pages: usize) -> BatchResult {
        self.transition(ptr, length, pages, true)
    }

    unsafe fn decommit(&self, ptr: NonNull<u8>, length: usize, pages: usize) -> BatchResult {
        self.transition(ptr, length, pages, false)
    }

    unsafe fn release(&self, ptr: NonNull<u8>, length: usize) -> ReleaseResult {
        self.releases.fetch_add(1, Relaxed);
        if self.retain.swap(false, Relaxed) {
            return ReleaseResult::Failed { still_owned: true };
        }
        assert_eq!(self.address.load(Acquire), ptr.addr().get());
        // SAFETY: Same origin, offset and layout as the matching reserve.
        unsafe {
            dealloc(
                ptr.as_ptr().sub(self.offset.load(Relaxed)),
                self.geometry(length),
            )
        };
        self.address.store(0, Release);
        if self.lose.swap(false, Relaxed) {
            ReleaseResult::Failed { still_owned: false }
        } else {
            ReleaseResult::Released
        }
    }

    fn supports_placement(&self, _: VmPlacementKind) -> bool {
        true
    }

    unsafe fn configure_placement(
        &self,
        _: NonNull<u8>,
        _: usize,
        _: VmPlacement<'_>,
    ) -> Result<(), VmPlacementError> {
        Err(VmPlacementError::Backend)
    }

    fn query_placement(&self, _: NonNull<u8>, _: usize) -> Result<usize, VmPlacementQueryError> {
        Err(VmPlacementQueryError::Unavailable)
    }
}
