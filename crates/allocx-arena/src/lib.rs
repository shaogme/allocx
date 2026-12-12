//! A bump allocator over one extent supplied by an [`allocx_source::ExtentSource`].
//! Individual blocks can be released logically; reset requires that no blocks remain live.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{cell::Cell, ptr::NonNull};

use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
    MemoryStatsParts, Release,
};
use allocx_source::{Extent, ExtentSource, SourceError};

/// An error returned while creating an arena, preserving the source for another attempt.
pub struct ArenaInitError<S> {
    source: S,
    error: SourceError,
}

impl<S> ArenaInitError<S> {
    /// Returns the fixed-size cause of initialization failure.
    pub const fn error(&self) -> SourceError {
        self.error
    }

    /// Maps the source failure to the allocation error used by Core capabilities.
    pub const fn alloc_error(&self) -> AllocError {
        match self.error {
            SourceError::Exhausted => AllocError::exhausted(),
            SourceError::Unsupported => AllocError::unsupported_layout(),
            SourceError::Backend { domain, code } => AllocError::backend(domain, code),
            _ => AllocError::corrupt_state(),
        }
    }

    /// Returns the source owner so the caller can retry or choose another strategy.
    pub fn into_source(self) -> S {
        self.source
    }
}

/// Why an arena cannot be reset yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ArenaResetError {
    /// At least one allocated block still has a live logical owner.
    OutstandingAllocations,
}

/// A single-extent bump allocator with explicit whole-region reset.
pub struct Arena<S: ExtentSource> {
    source: S,
    extent: Option<Extent>,
    cursor: Cell<usize>,
    live_blocks: Cell<usize>,
}

impl<S: ExtentSource> Arena<S> {
    /// Acquires one extent and stores the source and extent as a single allocation domain.
    pub fn try_new_in(mut source: S, request: AllocRequest) -> Result<Self, ArenaInitError<S>> {
        match source.try_acquire(request) {
            Ok(extent) => Ok(Self {
                source,
                extent: Some(extent),
                cursor: Cell::new(0),
                live_blocks: Cell::new(0),
            }),
            Err(error) => Err(ArenaInitError { source, error }),
        }
    }

    /// Returns the actual byte length of the acquired extent.
    pub fn capacity(&self) -> usize {
        self.extent.as_ref().map_or(0, Extent::len)
    }

    /// Returns bytes consumed from the extent, including alignment padding.
    pub fn used(&self) -> usize {
        self.cursor.get()
    }

    /// Rewinds the bump cursor when no live block owner remains.
    pub fn try_reset(&mut self) -> Result<(), ArenaResetError> {
        if self.live_blocks.get() != 0 {
            return Err(ArenaResetError::OutstandingAllocations);
        }
        self.cursor.set(0);
        Ok(())
    }

    fn extent(&self) -> Result<&Extent, AllocError> {
        self.extent.as_ref().ok_or(AllocError::corrupt_state())
    }
}

impl<S: ExtentSource> Drop for Arena<S> {
    fn drop(&mut self) {
        if self.live_blocks.get() == 0
            && let Some(extent) = self.extent.take()
        {
            // SAFETY: The extent is the unique one acquired from this source and the live block
            // count proves that no derived logical block remains (C5–C6, C10–C11).
            unsafe { self.source.release_extent(extent) };
        }
    }
}

// SAFETY: Each returned range is a disjoint aligned suffix of the one stable extent. Checked
// arithmetic and the live count are committed only after every bound succeeds (C1–C4, C7, C10–C11).
unsafe impl<S: ExtentSource> Allocate for Arena<S> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let extent = self.extent()?;
        let cursor = self.cursor.get();
        if cursor > extent.len() {
            return Err(AllocError::corrupt_state());
        }
        let remaining = extent.len() - cursor;
        let base = extent.base().as_ptr();
        // SAFETY: `cursor` is at most the extent length, so this is derived within or one past
        // the stable source range; `align_offset` is used only to find a valid in-range address.
        let current = unsafe { base.add(cursor) };
        let padding = current.align_offset(request.layout().align());
        if padding == usize::MAX || padding > remaining {
            return Err(AllocError::exhausted());
        }
        let aligned_offset = cursor
            .checked_add(padding)
            .ok_or(AllocError::unsupported_layout())?;
        let end = aligned_offset
            .checked_add(request.layout().size())
            .ok_or(AllocError::unsupported_layout())?;
        if end > extent.len() {
            return Err(AllocError::exhausted());
        }
        let next_live = self
            .live_blocks
            .get()
            .checked_add(1)
            .ok_or(AllocError::metadata_exhausted())?;
        // SAFETY: The checked end lies within the extent; deriving from its base preserves
        // provenance, and alignment was established by `align_offset` (C1–C3, C11).
        let pointer = unsafe { NonNull::new_unchecked(base.add(aligned_offset)) };
        self.cursor.set(end);
        self.live_blocks.set(next_live);
        Ok(pointer)
    }
}

// SAFETY: Each safe allocation increments the live count once, and Core requires each release to
// match that unique block's exact request in this same arena (C5–C6, C10).
unsafe impl<S: ExtentSource> Release for Arena<S> {
    unsafe fn release(&self, _pointer: NonNull<u8>, _request: AllocRequest) {
        if let Some(next_live) = self.live_blocks.get().checked_sub(1) {
            self.live_blocks.set(next_live);
        }
    }
}

impl<S: ExtentSource> Inspect for Arena<S> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_blocks: Some(self.live_blocks.get()),
            retained_bytes: Some(self.capacity()),
            ..MemoryStatsParts::default()
        });
        output.push_node("allocx-arena::Arena", None, parent, stats);
    }
}
