//! Shard placement is a hint. Releasing memory is an ownership decision.
//!
//! A root and all its lanes share one allocation domain. A lane overrides
//! *new* placement, never the endpoint responsible for a live block. The
//! default resize therefore allows migration, but still releases the old
//! block on its original endpoint. No in-place resize is promised.
//!
//! The default build uses immutable disjoint address windows and only Core.
//! `pools` adds safe, caller-backed Buddy and Slab constructors. The
//! experimental `owner-table` feature adds a caller-supplied directory for
//! non-windowed endpoints. Both features require parking-mutex support.
//! No variant adds object headers, a global allocator or implicit TLS.
//!
//! For collections that need a same-domain proof, anchor the complete
//! pipeline once with [`allocx_core::Domain::new`], not once per shard.
//!
//! A lane cannot be used as a domain certificate:
//! ```compile_fail
//! use allocx_core::{DomainMember, Release};
//! use allocx_shard::ShardedAllocator;
//! fn prove<A: Release>(root: &ShardedAllocator<A, 1>) {
//!     fn requires_proof(_: impl DomainMember) {}
//!     requires_proof(root.lane(0).expect("in range"));
//! }
//! ```
//! Shared allocator access cannot swap an endpoint:
//! ```compile_fail
//! use allocx_core::Release;
//! use allocx_shard::ShardedAllocator;
//! fn replace<A: Release>(root: &mut ShardedAllocator<A, 1>, other: A) {
//!     root.shards[0] = other;
//! }
//! ```
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

mod policy;
#[cfg(feature = "pools")]
mod pools;
#[cfg(feature = "owner-table")]
mod table;
mod windows;

pub use policy::{BuildError, ConfigError, FixedHome, HomeHint, ProbePolicy};
pub use windows::{Window, Windows};

#[cfg(feature = "pools")]
pub use windows::GrantWindows;

#[cfg(feature = "pools")]
pub use pools::{BuddyPool, FixedPools, PoolError, SlabPool};

#[cfg(feature = "owner-table")]
pub use table::{Bucket, BudgetedOwnerTable, OwnerTable};

use core::ptr::NonNull;

use allocx_core::{
    AllocError, AllocRequest, Allocate, BlockGuard, ErrorFlags, Inspect, InspectNodeIndex,
    InspectOutput, MemoryStats, Release, Trim, TrimError, TrimReport,
    grant::{GrantEndpoint, GrantGoal, GrantedBlock, RawGrant},
};

use windows::{RegistrationError, Routing};

#[cfg(feature = "owner-table")]
use allocx_core::{BudgetPort, Metadata};
#[cfg(feature = "owner-table")]
use core::mem::forget;

/// Independent endpoints with fixed ownership metadata. No global lock is
/// added; sharing requires the actual endpoints and placement hint to be Sync.
/// Sending payloads to other threads still requires normal synchronization.
///
/// ```compile_fail
/// use allocx_core::Release;
/// use allocx_shard::ShardedAllocator;
/// fn share<A: Release>(root: &ShardedAllocator<A, 1>) {
///     fn requires_sync(_: &impl Sync) {}
///     requires_sync(root);
/// }
/// ```
pub struct ShardedAllocator<A, const N: usize, H = FixedHome, M = Windows<N>> {
    shards: [A; N],
    home: H,
    owners: M,
    policy: ProbePolicy,
}

/// A borrowed allocator handle with a validated, fixed first candidate.
/// The lane does not pin a thread or set NUMA placement.
pub struct ShardLane<'a, A, const N: usize, H = FixedHome, M = Windows<N>> {
    root: &'a ShardedAllocator<A, N, H, M>,
    id: usize,
}

impl<A: Release, const N: usize, H: HomeHint> ShardedAllocator<A, N, H> {
    /// Binds ordered, nonempty, disjoint windows to the corresponding shards.
    /// Adjacent equal-sized windows use arithmetic lookup; all others use
    /// binary search. Membership only proves ownership **given** a live block.
    ///
    /// # Errors
    /// Invalid geometry, placement or probe limits return the owned inputs.
    ///
    /// # Safety
    /// All endpoints, including all legal aliases, must keep simultaneously
    /// live complete storage disjoint from each other and from metadata,
    /// including hidden headers, tails and both sides of a resize. No move,
    /// alias, trim or concurrent operation may replace a domain or invalidate
    /// another live block. All returned user ranges from shard i, including
    /// future acquisitions and internal fallback, must lie entirely within
    /// window i. Never reassign an address window, even when temporarily idle.
    /// Endpoint lock dependencies must not form reentrant cycles.
    pub unsafe fn try_windows(
        shards: [A; N],
        windows: [Window; N],
        home: H,
        policy: ProbePolicy,
    ) -> Result<Self, BuildError<A, N, H>> {
        let validation = policy
            .check(N, &home)
            .and_then(|()| Windows::validate(windows));
        match validation {
            // SAFETY: Geometry and placement were checked above. The caller
            // supplies domain continuity and cross-endpoint separation.
            Ok(owners) => Ok(unsafe { Self::bind_windows(shards, home, owners, policy) }),
            Err(cause) => Err(BuildError::new(cause, shards, home)),
        }
    }

    /// The immutable interval assigned to this index, if in bounds.
    pub fn window(&self, id: usize) -> Option<Window> {
        self.owners.window(id)
    }
}

#[cfg(feature = "owner-table")]
impl<'a, A: Release, const N: usize, H: HomeHint, const K: usize>
    ShardedAllocator<A, N, H, OwnerTable<'a, K>>
{
    /// Binds dynamic endpoints to an exclusive, fixed-size directory.
    /// No entry is evicted. Failure to register rolls back the allocation.
    ///
    /// # Errors
    /// Rejects empty dimensions, nonempty buckets, invalid placement and
    /// invalid probe counts. A failed constructor does not change the buckets.
    ///
    /// # Safety
    /// As for [`ShardedAllocator::try_windows`], every endpoint and alias
    /// must preserve its domain, all concurrently live complete storage must
    /// be mutually disjoint and separate from metadata, and lock dependencies
    /// must not form cycles. No address window restriction is needed. All
    /// blocks delivered here must return through this same root or its lanes.
    ///
    /// ```compile_fail
    /// use allocx_core::Release;
    /// use allocx_shard::{Bucket, FixedHome, OwnerTable, ProbePolicy, ShardedAllocator};
    /// fn escape<A: Release>(a: A) -> ShardedAllocator<A, 1, FixedHome, OwnerTable<'static, 2>> {
    ///     let mut local = [Bucket::new()];
    ///     unsafe { ShardedAllocator::try_table([a], &mut local, FixedHome::default(),
    ///                                         ProbePolicy::OnlyHome).expect("valid") }
    /// }
    /// ```
    pub unsafe fn try_table(
        shards: [A; N],
        buckets: &'a mut [Bucket<K>],
        home: H,
        policy: ProbePolicy,
    ) -> Result<Self, BuildError<A, N, H>> {
        let validation = policy
            .check(N, &home)
            .and_then(|()| OwnerTable::bind(buckets));
        match validation {
            Ok(owners) => Ok(Self {
                shards,
                home,
                owners,
                policy,
            }),
            Err(cause) => Err(BuildError::new(cause, shards, home)),
        }
    }
}

#[cfg(feature = "owner-table")]
impl<'a, A: Release, const N: usize, H: HomeHint, const K: usize, P: BudgetPort<Metadata>>
    ShardedAllocator<A, N, H, BudgetedOwnerTable<'a, K, P>>
{
    /// Binds all borrowed buckets against a fixed metadata budget. No
    /// budget operation occurs under a bucket lock or on the routing path.
    ///
    /// # Errors
    /// As for [`ShardedAllocator::try_table`], plus [`ConfigError::TableBudget`].
    /// Failed setup leaves both the buckets and the budget balance unchanged.
    ///
    /// # Safety
    /// The endpoint separation, routing, aliasing and lock-order obligations
    /// are exactly those of [`ShardedAllocator::try_table`]. A budget guard
    /// is not a certificate of disjointness or allocation ownership.
    pub unsafe fn try_budgeted_table(
        shards: [A; N],
        buckets: &'a mut [Bucket<K>],
        home: H,
        policy: ProbePolicy,
        port: &'a P,
    ) -> Result<Self, BuildError<A, N, H>> {
        let validation = policy
            .check(N, &home)
            .and_then(|()| BudgetedOwnerTable::bind(buckets, port));
        match validation {
            Ok(owners) => Ok(Self {
                shards,
                home,
                owners,
                policy,
            }),
            Err(cause) => Err(BuildError::new(cause, shards, home)),
        }
    }
}

impl<A, const N: usize, H, M> ShardedAllocator<A, N, H, M> {
    // SAFETY: As for try_windows. Only a controlled factory may supply a
    // GrantWindows proof covering the entire payload of each issued grant.
    pub(crate) unsafe fn bind_windows(
        shards: [A; N],
        home: H,
        owners: M,
        policy: ProbePolicy,
    ) -> Self {
        ShardedAllocator {
            shards,
            home,
            owners,
            policy,
        }
    }

    /// Overrides the first candidate for new allocations. An invalid index
    /// fails, rather than silently selecting a different shard.
    pub fn lane(&self, id: usize) -> Option<ShardLane<'_, A, N, H, M>> {
        (id < N).then_some(ShardLane { root: self, id })
    }

    /// Trims exactly one endpoint under exclusive root access. An invalid
    /// index returns None. Reports pertain to that layer's upstream, not
    /// necessarily the OS. Partial failure is forwarded without aggregation.
    pub fn try_trim_shard(
        &mut self,
        id: usize,
        target_bytes: usize,
    ) -> Option<Result<TrimReport, TrimError>>
    where
        A: Trim,
    {
        self.shards
            .get_mut(id)
            .map(|shard| shard.try_trim(target_bytes))
    }
}

impl<A: Release, const N: usize, H, M: Routing> ShardedAllocator<A, N, H, M> {
    #[inline]
    fn allocate_from(
        &self,
        index: usize,
        request: AllocRequest,
    ) -> Result<NonNull<u8>, AllocError> {
        // A successful home allocation need not consult the probe policy
        // or carry the (comparatively large) aggregate error through a loop.
        match BlockGuard::try_new(&self.shards[index], request) {
            Ok(guard) => self.publish(index, guard),
            Err(error) => self.retry(index, request, error),
        }
    }

    #[cold]
    fn retry(
        &self,
        mut index: usize,
        request: AllocRequest,
        mut prior: AllocError,
    ) -> Result<NonNull<u8>, AllocError> {
        for _ in 1..self.policy.attempts() {
            if prior.flags() != ErrorFlags::EXHAUSTED {
                break;
            }
            index = if index == N - 1 { 0 } else { index + 1 };
            match BlockGuard::try_new(&self.shards[index], request) {
                Ok(guard) => return self.publish(index, guard).map_err(|e| e.with_prior(prior)),
                Err(error) => prior = error.with_prior(prior),
            }
        }
        Err(prior)
    }

    #[inline]
    fn publish(&self, index: usize, guard: BlockGuard<'_, A>) -> Result<NonNull<u8>, AllocError> {
        // Never probe on registration failure. The endpoint lock has been
        // released and record drops its lock before the guard rolls back.
        match self.owners.record(index, guard.pointer(), guard.request()) {
            Ok(()) => Ok(guard.into_raw_parts().0),
            Err(RegistrationError::Outside) => Err(AllocError::corrupt_state()),
            #[cfg(feature = "owner-table")]
            Err(RegistrationError::Full) => Err(AllocError::metadata_exhausted()),
            #[cfg(feature = "owner-table")]
            Err(RegistrationError::Duplicate) => {
                // A broken endpoint may have returned a live address.
                // Never free the earlier owner's block.
                let _ = guard.into_raw_parts();
                Err(AllocError::corrupt_state())
            }
        }
    }

    #[inline]
    unsafe fn release_owned(&self, ptr: NonNull<u8>, request: AllocRequest) {
        // Remove a dynamic record *before* the allocator can reuse the
        // address. Never return later to erase a new generation's record.
        let Some(owner) = self
            .owners
            .take(ptr, request, N)
            .and_then(|id| self.shards.get(id))
        else {
            // Broken invariant: leaking is safer than guessing an owner.
            return;
        };
        // SAFETY: C5-C6 supply the unique live allocation and exact request.
        // The immutable windows or exact registration identify the only
        // endpoint which published it. No callback or other lock is held.
        unsafe { owner.release(ptr, request) };
    }
}

// SAFETY: Validated nonzero N and a bounded policy select valid endpoints.
// Constructors establish cross-shard storage separation and stable domains.
// Publication follows successful registration; pre-commit failures preserve
// old blocks. Placement affects no safety decision (C1-C4, C7, C10-C11).
unsafe impl<A: Release, const N: usize, H: HomeHint, M: Routing> Allocate
    for ShardedAllocator<A, N, H, M>
{
    #[inline]
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.allocate_from(self.home.hint(request) % N, request)
    }
}

// SAFETY: release_owned uses the original provenance and exact request.
// Core's default resize keeps both blocks live while it copies the requested
// ranges, which is valid across shards by construction (C5-C9).
unsafe impl<A: Release, const N: usize, H: HomeHint, M: Routing> Release
    for ShardedAllocator<A, N, H, M>
{
    #[inline]
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller satisfies C5-C6 for this root.
        unsafe { self.release_owned(ptr, request) };
    }
}

// SAFETY: A lane is a checked first index into the same immutable domain;
// it changes neither publication nor disjointness.
unsafe impl<A: Release, const N: usize, H: HomeHint, M: Routing> Allocate
    for ShardLane<'_, A, N, H, M>
{
    #[inline]
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.root.allocate_from(self.id, request)
    }
}

// SAFETY: Every lane borrows the root that published its allocations, with
// no independent metadata, counters or lifetime for the underlying blocks.
unsafe impl<A: Release, const N: usize, H: HomeHint, M: Routing> Release
    for ShardLane<'_, A, N, H, M>
{
    #[inline]
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        // SAFETY: All lanes share the root's exact C5-C6 obligations.
        unsafe { self.root.release_owned(ptr, request) };
    }
}

#[cfg(feature = "pools")]
impl<A, const N: usize, H> ShardedAllocator<A, N, H, GrantWindows<N>> {
    /// Immutable complete backing interval for a fixed-pool shard.
    pub fn window(&self, id: usize) -> Option<Window> {
        self.owners.window(id)
    }
}

impl<A: GrantEndpoint, const N: usize, H, M: Routing> ShardedAllocator<A, N, H, M> {
    fn grant_from(&self, mut index: usize, goal: GrantGoal) -> Result<RawGrant, AllocError> {
        let goal = self.owners.grant_goal(goal);
        let mut remaining = self.policy.attempts();
        let mut prior = None;
        loop {
            match GrantedBlock::try_new_in(goal, &self.shards[index]) {
                Ok(guard) => {
                    let result = self.register_grant(index, guard);
                    return match prior {
                        None => result,
                        Some(error) => result.map_err(|e| e.with_prior(error)),
                    };
                }
                Err((e, _)) => {
                    let error = match prior {
                        Some(prev) => e.with_prior(prev),
                        None => e,
                    };
                    if remaining <= 1 || error.flags() != ErrorFlags::EXHAUSTED {
                        return Err(error);
                    }
                    prior = Some(error);
                    remaining -= 1;
                    index = if index == N - 1 { 0 } else { index + 1 };
                }
            }
        }
    }

    fn register_grant(
        &self,
        index: usize,
        guard: GrantedBlock<&A>,
    ) -> Result<RawGrant, AllocError> {
        match self
            .owners
            .record_span(index, guard.pointer(), guard.request(), guard.granted_len())
        {
            // SAFETY: The same root now has the route and accepts the
            // obligation. No metadata lock remains held.
            Ok(()) => Ok(unsafe { guard.into_raw_grant() }),
            Err(RegistrationError::Outside) => Err(AllocError::corrupt_state()),
            #[cfg(feature = "owner-table")]
            Err(RegistrationError::Full) => Err(AllocError::metadata_exhausted()),
            #[cfg(feature = "owner-table")]
            Err(RegistrationError::Duplicate) => {
                // Broken endpoint: isolate instead of freeing a live alias.
                forget(guard);
                Err(AllocError::corrupt_state())
            }
        }
    }
}

// SAFETY: The immutable routing proof limits the ceiling before issuance.
// Register the actual complete span on its actual shard; replacement uses
// both registrations simultaneously, never a destructive remove-and-retry.
unsafe impl<A: GrantEndpoint, const N: usize, H: HomeHint, M: Routing> GrantEndpoint
    for ShardedAllocator<A, N, H, M>
{
    unsafe fn try_allocate_grant(&self, goal: GrantGoal) -> Result<RawGrant, AllocError> {
        self.grant_from(self.home.hint(goal.request()) % N, goal)
    }

    unsafe fn release_grant(&self, current: RawGrant) {
        let owner = self.owners.take_span(
            current.pointer(),
            current.request(),
            current.granted_len(),
            N,
        );
        if let Some(endpoint) = owner.and_then(|i| self.shards.get(i)) {
            // SAFETY: Exact match, record removed before address reuse.
            unsafe { endpoint.release_grant(current) };
        }
    }
}

// SAFETY: A lane changes only placement of newly issued grants. Current
// records always return through the root that issued them.
unsafe impl<A: GrantEndpoint, const N: usize, H: HomeHint, M: Routing> GrantEndpoint
    for ShardLane<'_, A, N, H, M>
{
    unsafe fn try_allocate_grant(&self, goal: GrantGoal) -> Result<RawGrant, AllocError> {
        self.root.grant_from(self.id, goal)
    }

    unsafe fn release_grant(&self, current: RawGrant) {
        // SAFETY: Same domain and grant as the root.
        unsafe { self.root.release_grant(current) };
    }
}

impl<A: Inspect, const N: usize, H, M> Inspect for ShardedAllocator<A, N, H, M> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let Some(root) = output.push_node(
            "allocx-shard::ShardedAllocator",
            None,
            parent,
            MemoryStats::default(),
        ) else {
            return;
        };
        for (id, shard) in self.shards.iter().enumerate() {
            let Some(node) = output.push_node(
                "allocx-shard::Shard",
                Some(id),
                Some(root),
                MemoryStats::default(),
            ) else {
                break;
            };
            shard.inspect(output, Some(node));
        }
    }
}

#[cfg(test)]
mod tests {
    use core::alloc::Layout;

    use allocx_core::{AllocError, AllocRequest};
    use allocx_testkit::{ModelAllocator, ModelConfig, TraceEvent, TracingAllocator};

    use super::{FixedHome, ProbePolicy, ShardedAllocator, Window, Windows};

    #[test]
    fn rejected_window_rolls_back_the_precise_real_allocation_before_publication() {
        let model = ModelAllocator::new(ModelConfig {
            region_bytes: 1024,
            max_alignment: 64,
            max_metadata_records: 2,
        })
        .expect("model");
        let trace = TracingAllocator::new(model, 4).expect("bounded trace");
        // Inject a wrong window directly into the internal registration
        // path. The underlying block is valid; do not call an unsafe public
        // constructor with a false confinement proof or publish any block.
        let fixture = ShardedAllocator {
            shards: [&trace],
            home: FixedHome::default(),
            owners: Windows::validate([Window::new(0, 1)]).expect("valid geometry"),
            policy: ProbePolicy::OnlyHome,
        };
        let req = AllocRequest::try_new(Layout::new::<[u64; 3]>()).expect("nonzero");
        assert_eq!(
            fixture.allocate_from(0, req),
            Err(AllocError::corrupt_state())
        );
        let events = trace.try_snapshot().expect("trace").events;
        assert!(matches!(events.as_slice(), [
            TraceEvent::Allocate { request: original, result: Ok(()), .. },
            TraceEvent::Release { request: returned, .. },
        ] if *original == req && *returned == req));
    }
}
