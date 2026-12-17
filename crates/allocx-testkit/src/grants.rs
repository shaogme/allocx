//! A bounded local oracle for issuance, exact request and accessible bytes.
//! Counts calls at this boundary, not any internal downstream replacements.
use core::{cell::Cell, ptr::NonNull};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, LiveBlock, Release, ResizeRange,
    validate_resize_ranges,
};

/// A one-shot pre-commit failure affecting issuance or resize, never release.
#[derive(Clone, Copy)]
pub enum GrantFault {
    /// Return this error before handing off to the endpoint.
    Refuse(AllocError),
    /// Run test code (possibly unwinding) before any handoff.
    Callback(fn()),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Empty,
    Pending,
    Live {
        pointer: NonNull<u8>,
        request: AllocRequest,
        grant: usize,
    },
}

struct Pending<'a>(&'a Cell<Slot>);

/// Fixed-space receipt checking wrapper for tests.
pub struct GrantRecorder<A, const N: usize = 16> {
    inner: A,
    slots: [Cell<Slot>; N],
    fault: Cell<Option<GrantFault>>,
    mismatches: Cell<usize>,
    resizes: Cell<usize>,
    generation: Cell<usize>,
    last_goal: Cell<Option<AllocGoal>>,
}

impl Slot {
    fn grant(current: &LiveBlock) -> Self {
        Self::Live {
            pointer: current.pointer(),
            request: current.request(),
            grant: current.granted_len(),
        }
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if self.0.get() == Slot::Pending {
            self.0.set(Slot::Empty);
        }
    }
}

impl<A, const N: usize> GrantRecorder<A, N> {
    /// Starts with no outstanding recorded blocks.
    pub const fn new(inner: A) -> Self {
        Self {
            inner,
            slots: [const { Cell::new(Slot::Empty) }; N],
            fault: Cell::new(None),
            mismatches: Cell::new(0),
            resizes: Cell::new(0),
            generation: Cell::new(0),
            last_goal: Cell::new(None),
        }
    }

    /// Inject an error or pre-commit unwind on the next issuance or resize.
    pub fn inject(&self, fault: GrantFault) {
        self.fault.set(Some(fault));
    }

    /// Number of exact protocol mismatches observed.
    pub fn mismatches(&self) -> usize {
        self.mismatches.get()
    }

    /// Successful issuance/renewal generation at this boundary, saturating.
    pub fn generation(&self) -> usize {
        self.generation.get()
    }

    /// Last successful input, including its ceiling even when no excess was used.
    pub fn last_goal(&self) -> Option<AllocGoal> {
        self.last_goal.get()
    }

    fn issued(&self, goal: AllocGoal) {
        self.generation.set(self.generation.get().saturating_add(1));
        self.last_goal.set(Some(goal));
    }

    /// Outer resize attempts, including refusals.
    pub fn resizes(&self) -> usize {
        self.resizes.get()
    }

    /// Counts live receipts without exposing any pointer for access.
    pub fn live(&self) -> usize {
        self.slots
            .iter()
            .filter(|s| matches!(s.get(), Slot::Live { .. }))
            .count()
    }

    /// Compares a proposed receipt without invoking a mismatched unsafe call.
    pub fn recognizes(&self, pointer: NonNull<u8>, request: AllocRequest, grant: usize) -> bool {
        self.slots.iter().any(|s| {
            s.get()
                == Slot::Live {
                    pointer,
                    request,
                    grant,
                }
        })
    }

    fn inject_next(&self) -> Result<(), AllocError> {
        match self.fault.take() {
            Some(GrantFault::Refuse(error)) => Err(error),
            Some(GrantFault::Callback(callback)) => {
                callback();
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn reserve(&self) -> Result<Pending<'_>, AllocError> {
        let slot = self
            .slots
            .iter()
            .find(|s| s.get() == Slot::Empty)
            .ok_or(AllocError::metadata_exhausted())?;
        slot.set(Slot::Pending);
        let guard = Pending(slot);
        self.inject_next()?;
        Ok(guard)
    }

    fn find(&self, receipt: Slot) -> Result<&Cell<Slot>, AllocError> {
        self.slots
            .iter()
            .find(|s| s.get() == receipt)
            .ok_or_else(|| {
                self.mismatches.set(self.mismatches.get().saturating_add(1));
                AllocError::corrupt_state()
            })
    }

    fn moving(&self, receipt: Slot) -> Result<&Cell<Slot>, AllocError> {
        self.resizes.set(self.resizes.get().saturating_add(1));
        let slot = self.find(receipt)?;
        self.inject_next()?;
        Ok(slot)
    }
}

// SAFETY: Reserve the slot before entering the inner domain. No fallible
// work remains after handoff; unrelated reentry uses different slots.
unsafe impl<A: Release, const N: usize> Allocate for GrantRecorder<A, N> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let slot = self.reserve()?;
        let current = self.inner.try_allocate(goal)?;
        self.issued(goal);
        slot.0.set(Slot::grant(&current));
        Ok(current)
    }
}

// SAFETY: Exactly one checked receipt per call; the slot stores evidence,
// not a second owner. Precommit faults never retire the current record.
unsafe impl<A: Release, const N: usize> Release for GrantRecorder<A, N> {
    unsafe fn release(&self, current: LiveBlock) {
        if let Ok(slot) = self.find(Slot::grant(&current)) {
            slot.set(Slot::Empty);
            // SAFETY: Consume the original grant once, without retagging it.
            unsafe { self.inner.release(current) };
        }
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_resize_ranges(current, goal, ranges)?;
        let slot = self.moving(Slot::grant(current))?;
        // SAFETY: Preserve uniqueness and mapping across the one handoff.
        unsafe { self.inner.try_resize(current, goal, ranges)? };
        self.issued(goal);
        slot.set(Slot::grant(current));
        Ok(())
    }
}
