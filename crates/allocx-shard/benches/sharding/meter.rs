//! Instrumentation for the single-worker capacity process only. The timing
//! build has neither these endpoint wrappers nor the extent counter.

use core::{
    ptr::NonNull,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

use super::pool::ROOT;
use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, Release, Trim,
    TrimError, TrimReport,
};

struct Counters {
    attempts: AtomicUsize,
    rejected: AtomicUsize,
    released: AtomicUsize,
}

impl Counters {
    const fn new() -> Self {
        Self {
            attempts: AtomicUsize::new(0),
            rejected: AtomicUsize::new(0),
            released: AtomicUsize::new(0),
        }
    }
}

static SLOTS: [Counters; 8] = [const { Counters::new() }; 8];
static LEASES: AtomicUsize = AtomicUsize::new(0);

pub(super) struct Ledger;

pub(super) struct Reading {
    pub(super) attempts: usize,
    pub(super) rejected: usize,
    pub(super) released: usize,
}

impl Ledger {
    pub(super) fn begin() {
        assert_eq!(Self::leased_bytes(), 0);
        for slot in &SLOTS {
            slot.attempts.store(0, Relaxed);
            slot.rejected.store(0, Relaxed);
            slot.released.store(0, Relaxed);
        }
    }

    pub(super) fn acquire() {
        LEASES.fetch_add(1, Relaxed);
    }

    pub(super) fn release() {
        LEASES.fetch_sub(1, Relaxed);
    }

    pub(super) fn leased_bytes() -> usize {
        LEASES.load(Relaxed) * ROOT
    }

    pub(super) fn read(id: usize) -> Reading {
        let slot = &SLOTS[id];
        Reading {
            attempts: slot.attempts.load(Relaxed),
            rejected: slot.rejected.load(Relaxed),
            released: slot.released.load(Relaxed),
        }
    }
}

pub(super) struct Metered<A> {
    inner: A,
    slot: usize,
    start: usize,
    bytes: usize,
}

impl<A> Metered<A> {
    pub(super) fn new(inner: A, slot: usize, start: usize, bytes: usize) -> Self {
        Self {
            inner,
            slot,
            start,
            bytes,
        }
    }
}

// SAFETY: The adapter neither changes requests nor manufactures pointers.
// It has no fallback, publication protocol or independent ownership.
unsafe impl<A: Allocate> Allocate for Metered<A> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let counters = &SLOTS[self.slot];
        counters.attempts.fetch_add(1, Relaxed);
        let result = self.inner.try_allocate(request);
        if result.is_err() {
            counters.rejected.fetch_add(1, Relaxed);
        }
        result
    }
}

// SAFETY: Same stable upstream, exact request and unchanged provenance.
// Addresses check the fixture invariant, never determine the release path.
unsafe impl<A: Release> Release for Metered<A> {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        let address = ptr.addr().get();
        assert!(
            (self.start..=self.start + self.bytes - request.layout().size()).contains(&address)
        );
        // SAFETY: Caller gave us this endpoint's live unique block and layout.
        unsafe { self.inner.release(ptr, request) };
        SLOTS[self.slot].released.fetch_add(1, Relaxed);
    }
}

// SAFETY: The exclusive inner allocator alone chooses which free storage
// it can return, while preserving all live ranges.
unsafe impl<A: Trim> Trim for Metered<A> {
    fn try_trim(&mut self, target: usize) -> Result<TrimReport, TrimError> {
        self.inner.try_trim(target)
    }
}

impl<A: Inspect> Inspect for Metered<A> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        self.inner.inspect(output, parent);
    }
}
