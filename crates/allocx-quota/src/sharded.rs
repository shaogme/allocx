mod ledger;

pub use allocx_observe::SnapshotError;
pub use ledger::{QuotaInitReason, QuotaSnapshot, Watermarks};

use core::fmt;

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, InPlaceResize, Inspect, InspectNodeIndex,
    InspectOutput, LiveBlock, MemoryStats, MemoryStatsParts, Release, ResizeRange, Trim, TrimError,
    TrimReport, validate_resize_ranges,
};
use allocx_observe::Observer;

use crate::QuotaLimits;
use ledger::{Config, Ledger};

/// A rejected configuration, with ownership of the untouched inner domain.
pub struct QuotaInitError<A> {
    inner: A,
    reason: QuotaInitReason,
}

/// Two-dimensional hard quota with per-lane idle credit and no per-block header.
///
/// Requests use the specified byte size and one block. Both are reserved in
/// one word before calling the inner allocator. Unused credit can temporarily
/// reside in another lane or be in transit. After one pressure sweep an
/// allocation may conservatively fail with `QuotaExceeded` even if aggregate
/// credit suffices. Use [`Watermarks::GLOBAL`] to turn off caching.
///
/// Calls on the root select lane zero. Only lanes of this same instance may
/// exchange live owners. This does not add synchronization to the inner
/// allocator, ensure fairness, bound retries or limit temporary physical bytes.
/// There are no TLS lookups or hidden allocations.
pub struct ShardedQuota<A: Release, const N: usize> {
    inner: A,
    limits: QuotaLimits,
    observer: Observer<N>,
    ledger: Ledger<N>,
}

/// A borrowed selection of a quota's idle-credit cache. Dropping a lane does
/// not retire its balance. Valid blocks may be released on another lane of
/// the same root with the exact request.
pub struct QuotaLane<'a, A: Release, const N: usize> {
    owner: &'a ShardedQuota<A, N>,
    index: usize,
}

impl<A> QuotaInitError<A> {
    /// Returns the configuration error.
    pub const fn reason(&self) -> QuotaInitReason {
        self.reason
    }

    /// Recovers the unchanged allocation domain.
    pub fn into_inner(self) -> A {
        self.inner
    }
}

impl<A> fmt::Debug for QuotaInitError<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuotaInitError")
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl<A: Release, const N: usize> ShardedQuota<A, N> {
    /// Constructs a fixed array of N nonempty lane choices without allocating.
    /// Significant bits of bytes and min(bytes, blocks) must fit one usize.
    /// A zero limit on either dimension disables allocations and requires zero watermarks.
    #[cfg(not(all(test, not(miri))))]
    pub const fn try_new(
        inner: A,
        limits: QuotaLimits,
        marks: Watermarks,
    ) -> Result<Self, QuotaInitError<A>> {
        let config = match Config::check(N, limits, marks) {
            Ok(config) => config,
            Err(reason) => return Err(QuotaInitError { inner, reason }),
        };
        Ok(Self {
            inner,
            limits,
            observer: Observer::new(),
            ledger: Ledger::new(config),
        })
    }

    #[cfg(all(test, not(miri)))]
    pub fn try_new(
        inner: A,
        limits: QuotaLimits,
        marks: Watermarks,
    ) -> Result<Self, QuotaInitError<A>> {
        let config = match Config::check(N, limits, marks) {
            Ok(config) => config,
            Err(reason) => return Err(QuotaInitError { inner, reason }),
        };
        Ok(Self {
            inner,
            limits,
            observer: Observer::new(),
            ledger: Ledger::new(config),
        })
    }

    /// Returns the configured limits (not the packed effective limits).
    pub const fn limits(&self) -> QuotaLimits {
        self.limits
    }

    /// Borrows an explicit lane, or returns None for an invalid index.
    pub fn lane(&self, index: usize) -> Option<QuotaLane<'_, A, N>> {
        (index < N).then_some(QuotaLane { owner: self, index })
    }

    fn first(&self) -> QuotaLane<'_, A, N> {
        QuotaLane {
            owner: self,
            index: 0,
        }
    }

    /// Makes one attempt to obtain a coherent node-local snapshot. In-flight
    /// requests and transfers are never exposed as committed live blocks.
    pub fn try_snapshot(&self) -> Result<QuotaSnapshot, SnapshotError> {
        self.observer.try_read(|| self.ledger.read())?
    }

    /// Retrieves an exclusive snapshot and re-enables disabled reader probes.
    pub fn snapshot_mut(&mut self) -> Result<QuotaSnapshot, SnapshotError> {
        self.observer.reset();
        self.ledger.read()
    }

    /// Returns all idle allowances to the global pool, without trimming or
    /// otherwise touching the underlying storage.
    pub fn reclaim_idle(&mut self) -> Result<(), AllocError> {
        self.ledger.collect()
    }
}

impl<A: Release, const N: usize> QuotaLane<'_, A, N> {
    fn resize<T>(
        &self,
        old: AllocRequest,
        new: AllocRequest,
        run: impl FnOnce() -> Result<T, AllocError>,
    ) -> Result<T, AllocError> {
        let _write = self.owner.observer.write(self.index);
        let before = old.layout().size();
        let after = new.layout().size();
        if after > before {
            let guard = self.owner.ledger.reserve(self.index, after - before, 0)?;
            let result = run()?;
            guard.commit();
            Ok(result)
        } else {
            let result = run()?;
            self.owner.ledger.give_back(self.index, before - after, 0);
            Ok(result)
        }
    }
}

// SAFETY: Reservations do not touch existing blocks. Only the unmodified
// result of one successful allocation is ever committed (C1–C4, C7, C10–C11).
unsafe impl<A: Release, const N: usize> Allocate for QuotaLane<'_, A, N> {
    fn try_allocate(&self, request: AllocGoal) -> Result<LiveBlock, AllocError> {
        let _write = self.owner.observer.write(self.index);
        let guard = self
            .owner
            .ledger
            .reserve(self.index, request.request().layout().size(), 1)?;
        let pointer = self.owner.inner.try_allocate(request.request().exact())?;
        guard.commit();
        Ok(pointer)
    }
}

// SAFETY: All lanes borrow the very same inner domain. Only the paired logical
// allowance is movable between shards, never a storage owner (C5–C8, C10).
unsafe impl<A: Release, const N: usize> Release for QuotaLane<'_, A, N> {
    unsafe fn release(&self, current: LiveBlock) {
        let _write = self.owner.observer.write(self.index);
        let request = current.request();
        // SAFETY: The exact request and unique live owner are unchanged.
        unsafe { self.owner.inner.release(current) };
        self.owner
            .ledger
            .give_back(self.index, request.layout().size(), 1);
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_resize_ranges(current, next, ranges)?;
        self.resize(current.request(), next.request(), || {
            // SAFETY: The unique owner and simultaneous mapping are forwarded exactly once.
            unsafe {
                self.owner
                    .inner
                    .try_resize(current, next.request().exact(), ranges)
            }
        })
    }
}

// SAFETY: Only an address-preserving inner resize can commit a charge.
unsafe impl<A: InPlaceResize, const N: usize> InPlaceResize for QuotaLane<'_, A, N> {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
    ) -> Result<(), AllocError> {
        self.resize(current.request(), next.request(), || {
            // SAFETY: Caller supplies the unique block with the exact old request.
            unsafe {
                self.owner
                    .inner
                    .try_resize_in_place(current, next.request().exact())
            }
        })
    }
}

// SAFETY: Lane zero always exists and preserves all inner contracts.
unsafe impl<A: Release, const N: usize> Allocate for ShardedQuota<A, N> {
    fn try_allocate(&self, request: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.first().try_allocate(request)
    }
}

// SAFETY: No independent allocation domains exist inside this root.
unsafe impl<A: Release, const N: usize> Release for ShardedQuota<A, N> {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: Ownership and exact request are passed to the same domain.
        unsafe { self.first().release(current) }
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        // SAFETY: The lane is an equivalent handle; mapping and requests are unchanged.
        unsafe { self.first().try_resize(current, next, ranges) }
    }
}

// SAFETY: Lane zero forwards this capability without moving storage.
unsafe impl<A: InPlaceResize, const N: usize> InPlaceResize for ShardedQuota<A, N> {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
    ) -> Result<(), AllocError> {
        // SAFETY: Same owner, same requests, same domain.
        unsafe { self.first().try_resize_in_place(current, next) }
    }
}

// SAFETY: Exclusive maintenance does not alter any client balance (C9).
unsafe impl<A: Trim, const N: usize> Trim for ShardedQuota<A, N> {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        self.inner.try_trim(target_bytes)
    }
}

impl<A: Release + Inspect, const N: usize> Inspect for QuotaLane<'_, A, N> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        self.owner.inspect(output, parent);
    }
}

impl<A: Release + Inspect, const N: usize> Inspect for ShardedQuota<A, N> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let attempt = self.try_snapshot();
        let snapshot = attempt.ok();
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_requested_bytes: snapshot.map(QuotaSnapshot::live_requested_bytes),
            live_blocks: snapshot.map(QuotaSnapshot::live_blocks),
            ..MemoryStatsParts::default()
        });
        let Some(node) = output.push_node("allocx-quota::ShardedQuota", None, parent, stats) else {
            return;
        };
        #[cfg(feature = "inspect-ext")]
        {
            use allocx_core::diagnostics::{
                Reading::{Exact, Unavailable},
                Reason, Window,
            };

            use crate::diag::SNAPSHOT;

            output.record(
                node,
                &SNAPSHOT,
                match attempt {
                    Ok(_) => Exact(1),
                    Err(SnapshotError::Busy) => Unavailable(Reason::Busy),
                    Err(SnapshotError::Disabled) => Unavailable(Reason::Disabled),
                    Err(SnapshotError::Corrupt) => Unavailable(Reason::InvalidState),
                },
                Window::Node,
            );
        }
        output.push_counter(
            node,
            "allocx-quota::max_live_bytes",
            self.limits.max_live_bytes(),
            false,
        );
        output.push_counter(
            node,
            "allocx-quota::max_live_blocks",
            self.limits.max_live_blocks(),
            false,
        );
        output.push_counter(
            node,
            "allocx-quota::snapshot_available",
            usize::from(snapshot.is_some()),
            false,
        );
        if let Some(sample) = snapshot {
            output.push_counter(
                node,
                "allocx-quota::cached_bytes",
                sample.cached().max_live_bytes(),
                false,
            );
            output.push_counter(
                node,
                "allocx-quota::cached_blocks",
                sample.cached().max_live_blocks(),
                false,
            );
        }
        self.inner.inspect(output, Some(node));
    }
}
