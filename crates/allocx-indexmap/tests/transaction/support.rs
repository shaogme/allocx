use allocx_bench::HostSystem;
use allocx_core::{AllocError, AllocGoal, Allocate, LiveBlock, Release, ResizeRange};
use allocx_testkit::GrantRecorder;
use core::cell::Cell;

#[derive(Clone, Copy)]
pub(crate) enum Failure {
    Error,
    Unwind,
}

pub(crate) struct Gate {
    tracker: GrantRecorder<HostSystem, 8>,
    operations: Cell<usize>,
    stop: Cell<Option<(usize, Failure)>>,
    sealed: Cell<bool>,
}

impl Gate {
    pub fn new() -> Self {
        Self {
            tracker: GrantRecorder::new(HostSystem),
            operations: Cell::new(0),
            stop: Cell::new(None),
            sealed: Cell::new(false),
        }
    }

    pub fn fail_on(&self, offset: usize, failure: Failure) {
        self.stop
            .set(Some((self.operations.get() + offset, failure)));
    }

    pub fn calls(&self) -> usize {
        self.operations.get()
    }

    pub fn generations(&self) -> usize {
        self.tracker.generation()
    }

    pub fn live(&self) -> usize {
        self.tracker.live()
    }

    pub fn mismatches(&self) -> usize {
        self.tracker.mismatches()
    }

    pub fn seal(&self, yes: bool) {
        self.sealed.set(yes);
    }

    fn refused(&self) -> bool {
        let next = self.operations.get() + 1;
        self.operations.set(next);
        if self.sealed.get() {
            return true;
        }
        match self.stop.get() {
            Some((pos, mode)) if pos == next => {
                self.stop.set(None);
                match mode {
                    Failure::Error => true,
                    Failure::Unwind => panic!("injected before allocator commit"),
                }
            }
            _ => false,
        }
    }
}

// SAFETY: Every failure or injected unwind precedes delegation. HostSystem
// establishes the actual authority, and the tracker retains the exact receipts.
unsafe impl Allocate for Gate {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        if self.refused() {
            return Err(AllocError::exhausted());
        }
        self.tracker.try_allocate(goal)
    }
}

// SAFETY: This test wrapper forwards the exact domain/record and does not
// allocate or unwind during release. Resize faults all occur precommit.
unsafe impl Release for Gate {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: The original same-domain release obligations are unchanged.
        unsafe { self.tracker.release(current) };
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        if self.refused() {
            return Err(AllocError::exhausted());
        }
        // SAFETY: The original exclusive receipt and ranges are forwarded as supplied.
        unsafe { self.tracker.try_resize(current, next, ranges) }
    }
}
