mod access;
mod ledger;

pub use access::QuotaAccessSnapshot;
pub use allocx_observe::SnapshotError;
pub use ledger::{QuotaInitReason, QuotaSnapshot, Watermarks};

use core::{fmt, num::NonZeroUsize};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, InPlaceResize, Inspect, InspectNodeIndex,
    InspectOutput, LiveBlock, LiveSlot, MemoryStats, MemoryStatsParts, Release, ResizeRange, Trim,
    TrimError, TrimReport, validate_resize_ranges,
};
use allocx_observe::Observer;

use crate::QuotaLimits;
use access::AccessBudget;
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
/// credit suffices. Use [`Watermarks::global()`] to turn off caching.
///
/// Calls on the root select lane zero. Only lanes of this same instance may
/// exchange live owners. This does not add synchronization to the inner
/// allocator, ensure fairness, bound retries or limit temporary physical bytes.
/// There are no TLS lookups or hidden allocations.
///
/// The default (E=0) mints exact tickets with no access ledger or accounting
/// gate. [ShardedQuota::try_with_access_limit] creates one root-wide E account:
/// every actually accessible byte is charged, including the request. The
/// shared gate serializes admission and refunds, never backend operations.
/// This is a logical client limit, not a physical peak or fairness guarantee.
pub struct ShardedQuota<A: Release, const N: usize, const E: usize = 0> {
    inner: A,
    limits: QuotaLimits,
    observer: Observer<N>,
    ledger: Ledger<N>,
    access: [AccessBudget; E],
}

/// A borrowed selection of a quota's idle-credit cache. Dropping a lane does
/// not retire its balance. Valid blocks may be released on another lane of
/// the same root with the exact request.
pub struct QuotaLane<'a, A: Release, const N: usize, const E: usize = 0> {
    owner: &'a ShardedQuota<A, N, E>,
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
    /// Constructs a fixed array of N lanes that only issue exact tickets.
    /// Significant bits of bytes and min(bytes, blocks) must fit one usize.
    /// A zero limit on either dimension disables allocations and requires zero watermarks.
    #[cfg(not(all(test, not(miri))))]
    pub const fn try_new(
        inner: A,
        limits: QuotaLimits,
        marks: Watermarks,
    ) -> Result<Self, QuotaInitError<A>> {
        ShardedQuota::from_accounts(inner, limits, marks, [])
    }

    /// Constructs a fixed array of N lanes that only issue exact tickets.
    /// Significant bits of bytes and min(bytes, blocks) must fit one usize.
    /// A zero limit on either dimension disables allocations and requires zero watermarks.
    #[cfg(all(test, not(miri)))]
    pub fn try_new(
        inner: A,
        limits: QuotaLimits,
        marks: Watermarks,
    ) -> Result<Self, QuotaInitError<A>> {
        ShardedQuota::from_accounts(inner, limits, marks, [])
    }

    /// Opts into grants up to a shared accessible-byte limit. Even exact
    /// requests consume this account. Some(0) admits no allocations.
    /// The additional limit does not need to fit the packed request word.
    #[cfg(not(all(test, not(miri))))]
    pub const fn try_with_access_limit(
        inner: A,
        limits: QuotaLimits,
        marks: Watermarks,
        max_access_bytes: usize,
    ) -> Result<ShardedQuota<A, N, 1>, QuotaInitError<A>> {
        ShardedQuota::from_accounts(inner, limits, marks, [AccessBudget::new(max_access_bytes)])
    }

    /// Opts into grants up to a shared accessible-byte limit. Even exact
    /// requests consume this account. Some(0) admits no allocations.
    /// The additional limit does not need to fit the packed request word.
    #[cfg(all(test, not(miri)))]
    pub fn try_with_access_limit(
        inner: A,
        limits: QuotaLimits,
        marks: Watermarks,
        max_access_bytes: usize,
    ) -> Result<ShardedQuota<A, N, 1>, QuotaInitError<A>> {
        ShardedQuota::from_accounts(inner, limits, marks, [AccessBudget::new(max_access_bytes)])
    }
}

impl<A: Release, const N: usize, const E: usize> ShardedQuota<A, N, E> {
    #[cfg(not(all(test, not(miri))))]
    const fn from_accounts(
        inner: A,
        limits: QuotaLimits,
        marks: Watermarks,
        access: [AccessBudget; E],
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
            access,
        })
    }

    #[cfg(all(test, not(miri)))]
    fn from_accounts(
        inner: A,
        limits: QuotaLimits,
        marks: Watermarks,
        access: [AccessBudget; E],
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
            access,
        })
    }

    /// Returns the configured limits (not the packed effective limits).
    pub const fn limits(&self) -> QuotaLimits {
        self.limits
    }

    /// Borrows an explicit lane, or returns None for an invalid index.
    pub fn lane(&self, index: usize) -> Option<QuotaLane<'_, A, N, E>> {
        (index < N).then_some(QuotaLane { owner: self, index })
    }

    fn first(&self) -> QuotaLane<'_, A, N, E> {
        QuotaLane {
            owner: self,
            index: 0,
        }
    }

    /// None means no excess can be issued. Some(0) rejects every request.
    pub const fn access_limit(&self) -> Option<usize> {
        match self.access.first() {
            Some(account) => Some(account.limit()),
            None => None,
        }
    }

    fn sample(&self) -> Result<QuotaAccessSnapshot, SnapshotError> {
        QuotaAccessSnapshot::sample(self.ledger.read()?, self.access.first())
    }

    /// Attempts one coherent read of Q, block count and the whole accessible
    /// prefix E. In-flight transactions are not presented as committed usage.
    pub fn try_access_snapshot(&self) -> Result<QuotaAccessSnapshot, SnapshotError> {
        self.observer.try_read(|| self.sample())?
    }

    /// Resets disabled observations, not the budgets or any committed debt.
    pub fn access_snapshot_mut(&mut self) -> Result<QuotaAccessSnapshot, SnapshotError> {
        self.observer.reset();
        self.sample()
    }

    /// Makes one attempt to obtain a coherent node-local request/block snapshot.
    pub fn try_snapshot(&self) -> Result<QuotaSnapshot, SnapshotError> {
        if E == 0 {
            self.observer.try_read(|| self.ledger.read())?
        } else {
            self.try_access_snapshot().map(QuotaAccessSnapshot::quota)
        }
    }

    /// Retrieves an exclusive snapshot and re-enables disabled reader probes.
    pub fn snapshot_mut(&mut self) -> Result<QuotaSnapshot, SnapshotError> {
        self.access_snapshot_mut().map(QuotaAccessSnapshot::quota)
    }

    /// Returns all idle allowances to the global pool, without trimming or
    /// otherwise touching the underlying storage.
    pub fn reclaim_idle(&mut self) -> Result<(), AllocError> {
        self.ledger.collect()
    }
}

impl<A: Release, const N: usize, const E: usize> QuotaLane<'_, A, N, E> {
    fn exact_resize<T>(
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
unsafe impl<A: Release, const N: usize, const E: usize> Allocate for QuotaLane<'_, A, N, E> {
    fn try_allocate(&self, request: AllocGoal) -> Result<LiveBlock, AllocError> {
        let _write = self.owner.observer.write(self.index);
        if let Some(access) = self.owner.access.first() {
            let pending = access.admit(&self.owner.ledger, self.index, (0, 0), request)?;
            let current = self.owner.inner.try_allocate(pending.goal())?;
            pending.settle(current.granted_len());
            return Ok(current);
        }
        let guard = self
            .owner
            .ledger
            .reserve(self.index, request.request().layout().size(), 1)?;
        let pointer = self.owner.inner.try_allocate(request.request().exact())?;
        guard.commit();
        Ok(pointer)
    }

    #[inline]
    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        ceiling: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        // SAFETY: The caller supplies the parts of a valid goal and a vacant slot.
        let goal = unsafe { AllocGoal::from_slot_args(request, ceiling) };
        let Some(access) = self.owner.access.first() else {
            *slot = LiveSlot::from_record(self.try_allocate(goal)?);
            return Ok(());
        };
        let _write = self.owner.observer.write(self.index);
        let pending = access.admit(&self.owner.ledger, self.index, (0, 0), goal)?;
        let (request, ceiling) = pending.goal().slot_args();
        // SAFETY: Lowering the ceiling preserves the valid pair; publication is in this very slot.
        unsafe { self.owner.inner.try_allocate_into(request, ceiling, slot)? };
        // SAFETY: Successful issuance published its one record.
        pending.settle(unsafe { slot.as_record().unwrap_unchecked() }.granted_len());
        Ok(())
    }
}

// SAFETY: All lanes borrow the very same inner domain. Only the paired logical
// allowance is movable between shards, never a storage owner (C5–C8, C10).
unsafe impl<A: Release, const N: usize, const E: usize> Release for QuotaLane<'_, A, N, E> {
    unsafe fn release(&self, current: LiveBlock) {
        let _write = self.owner.observer.write(self.index);
        let request = current.request();
        let granted = current.granted_len();
        // SAFETY: The exact request and unique live owner are unchanged.
        unsafe { self.owner.inner.release(current) };
        if let Some(access) = self.owner.access.first() {
            access.retire(
                &self.owner.ledger,
                self.index,
                request.layout().size(),
                granted,
            );
        } else {
            self.owner
                .ledger
                .give_back(self.index, request.layout().size(), 1);
        }
    }

    #[inline]
    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        let Some(access) = self.owner.access.first() else {
            // SAFETY: The caller supplies the uniquely owned, live slot.
            return unsafe { self.release(slot.take().unwrap_unchecked()) };
        };
        let _write = self.owner.observer.write(self.index);
        // SAFETY: Read only this live generation's charges before retirement.
        let record = unsafe { slot.as_record().unwrap_unchecked() };
        let requested = record.request().layout().size();
        let granted = record.granted_len();
        // SAFETY: Same domain. Do not inspect the cleared slot or look up the old address again.
        unsafe { self.owner.inner.release_from(slot) };
        access.retire(&self.owner.ledger, self.index, requested, granted);
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_resize_ranges(current, next, ranges)?;
        if let Some(access) = self.owner.access.first() {
            let _write = self.owner.observer.write(self.index);
            let pending = access.admit(
                &self.owner.ledger,
                self.index,
                (current.request().layout().size(), current.granted_len()),
                next,
            )?;
            // SAFETY: One complete renewal of the original ticket, with only its ceiling capped.
            unsafe {
                self.owner
                    .inner
                    .try_resize(current, pending.goal(), ranges)?
            };
            pending.settle(current.granted_len());
            return Ok(());
        }
        self.exact_resize(current.request(), next.request(), || {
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
unsafe impl<A: InPlaceResize, const N: usize, const E: usize> InPlaceResize
    for QuotaLane<'_, A, N, E>
{
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
    ) -> Result<(), AllocError> {
        if let Some(access) = self.owner.access.first() {
            let _write = self.owner.observer.write(self.index);
            let pending = access.admit(
                &self.owner.ledger,
                self.index,
                (current.request().layout().size(), current.granted_len()),
                next,
            )?;
            // SAFETY: One complete renewal of the original ticket, with only its ceiling capped.
            unsafe {
                self.owner
                    .inner
                    .try_resize_in_place(current, pending.goal())?
            };
            pending.settle(current.granted_len());
            return Ok(());
        }
        self.exact_resize(current.request(), next.request(), || {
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
unsafe impl<A: Release, const N: usize, const E: usize> Allocate for ShardedQuota<A, N, E> {
    fn try_allocate(&self, request: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.first().try_allocate(request)
    }

    #[inline]
    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        ceiling: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        if E == 0 {
            // SAFETY: Keep the ordinary root's value adapter. The input parts are valid.
            let goal = unsafe { AllocGoal::from_slot_args(request, ceiling) };
            *slot = LiveSlot::from_record(self.try_allocate(goal)?);
            return Ok(());
        }
        // SAFETY: Lane zero is the same domain; pass the original empty slot.
        unsafe { self.first().try_allocate_into(request, ceiling, slot) }
    }
}

// SAFETY: No independent allocation domains exist inside this root.
unsafe impl<A: Release, const N: usize, const E: usize> Release for ShardedQuota<A, N, E> {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: Ownership and exact request are passed to the same domain.
        unsafe { self.first().release(current) }
    }

    #[inline]
    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        if E == 0 {
            // SAFETY: The ordinary root retires the unique record by value.
            return unsafe { self.release(slot.take().unwrap_unchecked()) };
        }
        // SAFETY: The same domain consumes the ticket from its live slot.
        unsafe { self.first().release_from(slot) }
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
unsafe impl<A: InPlaceResize, const N: usize, const E: usize> InPlaceResize
    for ShardedQuota<A, N, E>
{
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
unsafe impl<A: Trim, const N: usize, const E: usize> Trim for ShardedQuota<A, N, E> {
    fn try_trim(&mut self, target_bytes: usize) -> Result<TrimReport, TrimError> {
        self.inner.try_trim(target_bytes)
    }
}

impl<A: Release + Inspect, const N: usize, const E: usize> Inspect for QuotaLane<'_, A, N, E> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        self.owner.inspect(output, parent);
    }
}

impl<A: Release + Inspect, const N: usize, const E: usize> Inspect for ShardedQuota<A, N, E> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let attempt = self.try_access_snapshot();
        let access = attempt.ok();
        let snapshot = access.map(QuotaAccessSnapshot::quota);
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
        if let Some(limit) = self.access_limit() {
            output.push_counter(node, "allocx-quota::max_access_bytes", limit, false);
            if let Some(sample) = access {
                output.push_counter(
                    node,
                    "allocx-quota::live_accessible_bytes",
                    sample.live_accessible_bytes(),
                    false,
                );
            }
        }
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
