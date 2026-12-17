//! Audit binary only: one thread, explicitly bracketed build and drop.
//! Neither CSV formatting nor the trace vectors are charged to a tree.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    io::{Error, Result as IoResult},
    ptr::NonNull,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
};

use allocx_core::{AllocError, AllocGoal, Allocate, LiveBlock, Release};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static DENY: AtomicBool = AtomicBool::new(false);
static DENIED: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);
static BLOCKS: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
/// Counting system allocator. Only an audit executable may install it as
/// its global allocator, so it also sees allocations made by std.
pub struct Meter;

// SAFETY: The original pointer and layout are always passed unchanged to
// System. The counting path only updates atomics and cannot allocate or panic.
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Forwarding the caller's valid non-zero layout.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() && ACTIVE.load(Relaxed) {
            let previous = BYTES.fetch_add(layout.size(), Relaxed);
            PEAK.fetch_max(previous.wrapping_add(layout.size()), Relaxed);
            BLOCKS.fetch_add(1, Relaxed);
            ALLOCATIONS.fetch_add(1, Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if ACTIVE.load(Relaxed) {
            BYTES.fetch_sub(layout.size(), Relaxed);
            BLOCKS.fetch_sub(1, Relaxed);
        }
        // SAFETY: Forwarding the original block and layout from System.
        unsafe { System.dealloc(ptr, layout) };
    }
}

// SAFETY: Successful requests pass directly through the System adapter;
// injection fails without touching other live requests or the global heap.
unsafe impl Allocate for Meter {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        if DENY.load(Relaxed) {
            DENIED.fetch_add(1, Relaxed);
            return Err(AllocError::exhausted());
        }
        // SAFETY: AllocRequest contains a valid nonzero Layout.
        let ptr = NonNull::new(unsafe { self.alloc(*request.layout()) })
            .ok_or_else(AllocError::exhausted)?;
        // SAFETY: One fresh allocation with exactly the requested layout.
        Ok(unsafe { LiveBlock::issue(ptr, goal, request.layout().size()) })
    }
}

// SAFETY: All successful allocations use the metered System adapter with the unmodified request.
unsafe impl Release for Meter {
    unsafe fn release(&self, current: LiveBlock) {
        let ptr = current.pointer();
        let request = current.request();
        // SAFETY: The caller owns this live block and supplies its exact layout.
        unsafe { self.dealloc(ptr.as_ptr(), *request.layout()) }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Snapshot {
    pub(super) bytes: usize,
    pub(super) blocks: usize,
    pub(super) peak: usize,
    pub(super) allocations: usize,
}

pub(super) struct Session;

impl Session {
    pub(super) fn start() -> Self {
        assert!(!ACTIVE.load(Relaxed));
        for counter in [&BYTES, &BLOCKS, &PEAK, &ALLOCATIONS, &DENIED] {
            counter.store(0, Relaxed);
        }
        ACTIVE.store(true, Relaxed);
        Self
    }

    pub(super) fn snapshot(&self) -> Snapshot {
        Snapshot {
            bytes: BYTES.load(Relaxed),
            blocks: BLOCKS.load(Relaxed),
            peak: PEAK.load(Relaxed),
            allocations: ALLOCATIONS.load(Relaxed),
        }
    }

    pub(super) fn reject(&self) {
        DENY.store(true, Relaxed);
    }

    pub(super) fn denied(&self) -> bool {
        DENIED.load(Relaxed) != 0
    }

    pub(super) fn close(self) -> IoResult<()> {
        let final_state = self.snapshot();
        drop(self);
        if final_state.bytes != 0 || final_state.blocks != 0 {
            return Err(Error::other("non-zero post-drop tree balance"));
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        ACTIVE.store(false, Relaxed);
        DENY.store(false, Relaxed);
    }
}
