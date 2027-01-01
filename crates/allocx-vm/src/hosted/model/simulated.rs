//! In-process mapping simulator: real aligned provenance, no OS calls.

use core::{
    cell::UnsafeCell,
    mem::align_of,
    ptr::NonNull,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use crate::{
    VmPlacement, VmPlacementError, VmPlacementKind, VmPlacementQueryError,
    hosted::backend::{BatchResult, ReleaseResult, ReserveFailure, VmBackend},
};

const PAGE: usize = 4096;
const LEN: usize = 8 * PAGE;
const REGION_ALIGN: usize = 2 * PAGE;
// A static with 8 KiB alignment exceeds the MSVC PE section alignment.
// Align a subrange instead, leaving one extra byte for the fault injector.
const STORAGE_LEN: usize = LEN + REGION_ALIGN;

pub(super) struct Injection {
    calls: AtomicUsize,
    failure: AtomicUsize,
    prefix: AtomicUsize,
    uncertain: AtomicBool,
}

pub(super) struct Simulated {
    bytes: UnsafeCell<[u8; STORAGE_LEN]>,
    claimed: AtomicBool,
    misaligned: AtomicBool,
    reserve: Injection,
    commit: Injection,
    discard: Injection,
    release: Injection,
}

const _: () = assert!(align_of::<Simulated>() <= PAGE);

impl Injection {
    const fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            failure: AtomicUsize::new(usize::MAX),
            prefix: AtomicUsize::new(0),
            uncertain: AtomicBool::new(false),
        }
    }

    pub(super) fn count(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }

    pub(super) fn fail_after(&self, successful: usize, uncertain: bool) {
        self.failure
            .store(self.count() + successful, Ordering::Relaxed);
        self.uncertain.store(uncertain, Ordering::Relaxed);
    }

    pub(super) fn fail_with_prefix(&self, prefix: usize) {
        self.fail_after(0, true);
        self.prefix.store(prefix, Ordering::Relaxed);
    }

    fn run(&self) -> BatchResult {
        let index = self.calls.fetch_add(1, Ordering::Relaxed);
        if index == self.failure.load(Ordering::Relaxed) {
            return BatchResult::Failed {
                confirmed: self.prefix.swap(0, Ordering::Relaxed),
                uncertain: usize::from(self.uncertain.load(Ordering::Relaxed)),
            };
        }
        BatchResult::Complete
    }
}

impl Simulated {
    pub(super) const fn page_size() -> usize {
        PAGE
    }

    pub(super) const fn length() -> usize {
        LEN
    }

    pub(super) const fn new() -> Self {
        Self {
            bytes: UnsafeCell::new([0; STORAGE_LEN]),
            claimed: AtomicBool::new(false),
            misaligned: AtomicBool::new(false),
            reserve: Injection::new(),
            commit: Injection::new(),
            discard: Injection::new(),
            release: Injection::new(),
        }
    }

    pub(super) const fn reserve_fault(&self) -> &Injection {
        &self.reserve
    }

    pub(super) const fn commit_fault(&self) -> &Injection {
        &self.commit
    }

    pub(super) const fn discard_fault(&self) -> &Injection {
        &self.discard
    }

    pub(super) const fn release_fault(&self) -> &Injection {
        &self.release
    }

    pub(super) fn misalign_reservations(&self) {
        self.misaligned.store(true, Ordering::Relaxed);
    }
}

// SAFETY: Only one mapping owner can claim the region at a time. Neither the
// backend nor the test harness accesses the bytes while a mapping is live.
unsafe impl Sync for Simulated {}

// SAFETY: Storage has static lifetime, page alignment and the capacity checked
// below. The source passes a whole, unleased mapping on every release.
unsafe impl VmBackend for Simulated {
    fn page_size(&self) -> Option<usize> {
        Some(PAGE)
    }

    fn reserve(&self, length: usize) -> Result<NonNull<u8>, ReserveFailure> {
        if let BatchResult::Failed { uncertain, .. } = self.reserve.run() {
            return if uncertain != 0 {
                Err(ReserveFailure::OwnershipLost)
            } else {
                Err(ReserveFailure::Denied)
            };
        }
        if length > LEN || self.claimed.swap(true, Ordering::AcqRel) {
            return Err(ReserveFailure::Denied);
        }
        let storage = self.bytes.get().cast::<u8>();
        let phase = storage.align_offset(REGION_ALIGN);
        debug_assert!(phase < REGION_ALIGN);
        let offset = phase + usize::from(self.misaligned.load(Ordering::Relaxed));
        // SAFETY: Offset is at most REGION_ALIGN, leaving LEN bytes in storage.
        let base = unsafe { storage.add(offset) };
        Ok(NonNull::new(base).expect("static mapping"))
    }

    unsafe fn commit(&self, _: NonNull<u8>, _: usize, _: usize) -> BatchResult {
        self.commit.run()
    }

    unsafe fn decommit(&self, _: NonNull<u8>, _: usize, _: usize) -> BatchResult {
        self.discard.run()
    }

    unsafe fn release(&self, _: NonNull<u8>, _: usize) -> ReleaseResult {
        if let BatchResult::Failed { uncertain, .. } = self.release.run() {
            return ReleaseResult::Failed {
                still_owned: uncertain == 0,
            };
        }
        self.claimed.store(false, Ordering::Release);
        ReleaseResult::Released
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
        Err(VmPlacementQueryError::Unsupported)
    }
}
