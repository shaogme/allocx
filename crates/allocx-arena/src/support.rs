use core::ptr::NonNull;

use allocx_core::{AllocError, AllocRequest};
use allocx_source::{Extent, SourceError};

const SPARE: usize = 0;
const EMPTY: usize = 1;

pub(super) struct Chunk {
    #[cfg(feature = "diagnostic-events")]
    padding: Option<usize>,
    extent: Extent,
    capacity: usize,
    cursor: usize,
    live: usize,
}

impl Chunk {
    pub(super) const fn spare_index() -> usize {
        SPARE
    }

    pub(super) const fn empty_index() -> usize {
        EMPTY
    }

    pub(super) fn new(extent: Extent, capacity: usize) -> Self {
        Self {
            #[cfg(feature = "diagnostic-events")]
            padding: Some(0),
            extent,
            capacity,
            cursor: 0,
            live: 0,
        }
    }

    pub(super) fn fit(&self, cursor: usize, request: AllocRequest) -> Option<(NonNull<u8>, usize)> {
        // SAFETY: cursor stays within or one past the lease. Alignment is
        // computed from the real address, including unaligned caller slices.
        let current = unsafe { self.extent.base().add(cursor) };
        let padding = current.as_ptr().align_offset(request.layout().align());
        let offset = cursor.checked_add(padding)?;
        let end = offset.checked_add(request.layout().size())?;
        if end > self.capacity {
            return None;
        }
        // SAFETY: nonzero size and checked end prove the start is in range.
        Some((unsafe { self.extent.base().add(offset) }, end))
    }

    pub(super) fn extent(&self) -> &Extent {
        &self.extent
    }

    pub(super) fn capacity(&self) -> usize {
        self.capacity
    }

    pub(super) fn cursor(&self) -> usize {
        self.cursor
    }

    pub(super) fn set_cursor(&mut self, cursor: usize) {
        self.cursor = cursor;
    }

    pub(super) fn live(&self) -> usize {
        self.live
    }

    pub(super) fn set_live(&mut self, live: usize) {
        self.live = live;
    }

    #[cfg(feature = "diagnostic-events")]
    pub(super) fn padding(&self) -> Option<usize> {
        self.padding
    }

    #[cfg(feature = "diagnostic-events")]
    pub(super) fn set_padding(&mut self, padding: Option<usize>) {
        self.padding = padding;
    }

    pub(super) fn into_extent(self) -> Extent {
        self.extent
    }
}

/// An error returned while creating an arena, preserving the source for another attempt.
pub struct ArenaInitError<S> {
    source: S,
    error: SourceError,
}

impl<S> ArenaInitError<S> {
    pub(super) fn new(source: S, error: SourceError) -> Self {
        Self { source, error }
    }

    /// Returns the fixed-size cause of initialization failure.
    pub const fn error(&self) -> SourceError {
        self.error
    }

    /// Maps the source failure to the allocation error used by Core capabilities.
    pub const fn alloc_error(&self) -> AllocError {
        self.error.alloc_error()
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

/// Whether a callback's allocations could be completely rewound. Both outcomes
/// preserve its return value. An outstanding child also blocks all ancestors.
#[derive(Debug, Eq, PartialEq)]
#[must_use]
pub enum ScopeOutcome<R> {
    /// All blocks from the frame were released; its storage is reusable.
    Rewound(R),
    /// A forgotten owner or raw allocation kept storage live.
    OutstandingAllocations(R),
}

#[cfg(feature = "inspect-ext")]
mod metric_defs {
    use allocx_core::diagnostic_metrics;

    diagnostic_metrics! {"allocx-arena";
        USED:"used_bytes",Gauge,Bytes,Scalar,Current;
        CAPACITY:"capacity_bytes",Gauge,Bytes,Scalar,Current;
        BLOCKED:"blocked_scopes",Counter,Events,Scalar,SinceInit;
        REQUESTED:"live_request_bytes",Gauge,Bytes,Scalar,Current;
        PADDING:"padding_bytes",Gauge,Bytes,Scalar,Current;
        DEAD:"dead_bytes",Gauge,Bytes,Scalar,Current;
    }
}

#[cfg(feature = "inspect-ext")]
/// Arena gauges and, with `diagnostic-events`, its accumulated scope events.
/// `USED` includes requested live bytes, padding, and dead bytes below active
/// cursors; it is not total retained backing capacity. Padding and dead bytes
/// share a selected scan of the segment directory.
pub mod diag {
    pub use super::metric_defs::{BLOCKED, CAPACITY, DEAD, PADDING, REQUESTED, USED};
}
