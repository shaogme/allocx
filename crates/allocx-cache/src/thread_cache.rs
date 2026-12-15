//! A thread/fiber-local cache with explicit registration and retirement.

mod budget;
mod class;
mod control;
mod counters;
mod events;
#[cfg(feature = "inspect-ext")]
pub use events::{ClassEvents, diag};
pub use events::{ClassInstrumentation, NoClassEvents};
#[cfg(all(test, not(miri)))]
mod loom_tests;
mod registry;
mod retention;
#[cfg(test)]
mod verify;

#[cfg(feature = "managed-retire")]
pub use self::registry::{ReapBudget, ReapScan, RetiredWork};
pub use self::{
    budget::{CacheBudget, CacheMetadata, CachePolicy},
    class::{ThreadCacheClass, ThreadCacheClassError, ThreadCacheTableError},
    counters::CacheSnapshot,
    registry::{ContextError, OwnerRegistry, Registration},
    retention::{DrainReport, WorkBudget},
};

use self::{
    control::MAX_TAG,
    registry::{Access, Controller},
    retention::Retention,
};
use allocx_core::{
    AllocError, AllocRequest, Allocate, BudgetCharge, BudgetError, BudgetHold, Inspect,
    InspectNodeIndex, InspectOutput, Release, Unmetered,
};
use core::{
    cell::UnsafeCell,
    error::Error,
    fmt::{self, Display, Formatter},
    mem::{MaybeUninit, size_of},
    ptr::NonNull,
    sync::atomic::{AtomicU8, Ordering},
};

const EMPTY: u8 = 0;
const INITIALIZING: u8 = 1;
const READY: u8 = 2;

/// Why static thread-cache storage could not be initialized.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ThreadCacheInitError {
    /// The class table or its fixed retention bound is invalid.
    InvalidTable(ThreadCacheTableError),
    /// Another caller acquired this storage.
    AlreadyInitialized,
    /// This registry is already bound to another cache.
    AlreadyLeased,
    /// The registry is empty or its tags cannot be represented.
    InvalidCapacity,
    /// Invalid watermarks, instance limit, or zero ticket or maintenance batch.
    InvalidPolicy,
    /// Static storage could not be charged before the one-time binding.
    Metadata(BudgetError),
}

impl Display for ThreadCacheInitError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTable(err) => Display::fmt(err, f),
            Self::AlreadyInitialized => f.write_str("thread cache already initialized"),
            Self::AlreadyLeased => f.write_str("registry already leased"),
            Self::InvalidCapacity => f.write_str("invalid registry capacity"),
            Self::Metadata(err) => write!(f, "cache metadata admission failed: {err:?}"),
            Self::InvalidPolicy => f.write_str("invalid cache policy or budget"),
        }
    }
}

impl Error for ThreadCacheInitError {}

/// An explicit cache over one static upstream. A class always uses the same normalized
/// backing request, including the prefix, even when registration fails. Foreign, bypass
/// and expired registrations release directly to that upstream.
///
/// Register once per worker to cache. A context is a pthread on supported Unix targets
/// and a fiber on Windows. Do not terminate operations asynchronously, unload this code
/// while keys are live, or invoke from signal handlers. A missing TLS destructor can
/// strand a slot and its charges, never authorize another party to inspect its table.
pub struct ThreadCache<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    P: CacheMetadata = Unmetered,
    E: ClassInstrumentation<C> = NoClassEvents,
> {
    events: E,
    controller: &'static Controller<A, C, S, P>,
}

/// Static cache configuration for [`ThreadCacheStorage::try_init_budgeted`].
pub struct CacheConfig<const C: usize> {
    /// Sorted payload classes.
    pub classes: [ThreadCacheClass; C],
    /// Retention limits for both empty credits and cached storage.
    pub budget: Option<CacheBudget<C>>,
    /// Local credit and cooperative refill policy.
    pub policy: CachePolicy,
}

/// A one-time publication cell for a thread cache, independent of registry capacity.
pub struct ThreadCacheStorage<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    P: CacheMetadata = Unmetered,
    E: ClassInstrumentation<C> = NoClassEvents,
> {
    state: AtomicU8,
    value: UnsafeCell<MaybeUninit<ThreadCache<A, C, S, P, E>>>,
}

// SAFETY: Only the successful initializer writes the value; acquire readers require
// READY, which is terminal. A failed lease never writes or exposes a partial value.
unsafe impl<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    P: CacheMetadata,
    E: ClassInstrumentation<C>,
> Sync for ThreadCacheStorage<A, C, S, P, E>
{
}

impl<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    P: CacheMetadata,
    E: ClassInstrumentation<C>,
> Default for ThreadCacheStorage<A, C, S, P, E>
{
    fn default() -> Self {
        Self::new()
    }
}

impl<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    P: CacheMetadata,
    E: ClassInstrumentation<C>,
> ThreadCacheStorage<A, C, S, P, E>
{
    /// Creates empty static storage, without allocating.
    pub const fn new() -> Self {
        Self {
            state: AtomicU8::new(EMPTY),
            value: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    /// One-time lifetime charge for the static storage and complete registry.
    pub const fn metadata_bytes<const N: usize>() -> usize {
        size_of::<Self>() + size_of::<OwnerRegistry<A, C, S, N, P>>()
    }

    /// Bind static storage once. Metadata is held permanently for this
    /// non-reusable registry. Every normalized block separately retains its
    /// prefix from acquisition to actual upstream return, including while live.
    pub fn try_init_budgeted<const N: usize>(
        &'static self,
        upstream: &'static A,
        registry: &'static OwnerRegistry<A, C, S, N, P>,
        config: CacheConfig<C>,
        metadata: P,
    ) -> Result<&'static ThreadCache<A, C, S, P, E>, ThreadCacheInitError> {
        let CacheConfig {
            classes,
            budget,
            policy,
        } = config;
        if N == 0 || N > MAX_TAG {
            return Err(ThreadCacheInitError::InvalidCapacity);
        }
        if policy.credit_batch == 0 || policy.flush_batch == 0 || budget.is_some_and(|b| !b.valid())
        {
            return Err(ThreadCacheInitError::InvalidPolicy);
        }
        Self::validate(&classes, N).map_err(ThreadCacheInitError::InvalidTable)?;
        let fixed = BudgetCharge::metadata(Self::metadata_bytes::<N>());
        let hold = metadata
            .try_hold(fixed)
            .map_err(ThreadCacheInitError::Metadata)?;
        self.state
            .compare_exchange(EMPTY, INITIALIZING, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| ThreadCacheInitError::AlreadyInitialized)?;
        let Some(claim) = registry.claim() else {
            self.state.store(EMPTY, Ordering::Release);
            return Err(ThreadCacheInitError::AlreadyLeased);
        };
        hold.commit(fixed);
        let controller = claim.install(Retention::with_metadata(
            upstream, classes, budget, policy, metadata,
        ));
        // SAFETY: Only this writer may initialize the storage. It will never be written again.
        let cache = unsafe {
            &*(*self.value.get()).write(ThreadCache {
                controller,
                events: E::new(),
            })
        };
        self.state.store(READY, Ordering::Release);
        Ok(cache)
    }

    fn validate(
        classes: &[ThreadCacheClass; C],
        slots: usize,
    ) -> Result<(), ThreadCacheTableError> {
        let mut previous_key = None;
        let mut total = 0usize;
        for class in classes {
            let layout = *class.request().layout();
            let key = (layout.size(), layout.align());
            if previous_key.is_some_and(|previous| previous >= key) {
                return Err(ThreadCacheTableError::UnsortedOrDuplicate);
            }
            previous_key = Some(key);
            total = total
                .checked_add(class.storage_request().layout().size())
                .ok_or(ThreadCacheTableError::RetainedCapacityOverflow)?;
        }
        total
            .checked_mul(S)
            .and_then(|bytes| bytes.checked_mul(slots))
            .ok_or(ThreadCacheTableError::RetainedCapacityOverflow)?;
        Ok(())
    }

    /// Returns the initialized cache; never waits for an in-progress initializer.
    pub fn get(&'static self) -> Option<&'static ThreadCache<A, C, S, P, E>> {
        if self.state.load(Ordering::Acquire) != READY {
            return None;
        }
        // SAFETY: READY publishes an immutable, fully initialized value.
        Some(unsafe { (&*self.value.get()).assume_init_ref() })
    }
}

impl<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    P: CacheMetadata,
    E: ClassInstrumentation<C>,
> ThreadCache<A, C, S, P, E>
{
    /// Idempotently enables caching for the calling context. No upstream allocation.
    pub fn try_register_current_thread(&self) -> Result<Registration, ContextError> {
        self.controller.register()
    }

    /// Irrevocably detaches this registration and returns all its cached storage.
    /// Blocks held by users stay valid. Late returns bypass any newer registration.
    pub fn retire_current_thread(&self) -> Result<DrainReport, ContextError> {
        self.controller.retire()
    }

    /// Number of locally cached blocks, or zero if unavailable.
    pub fn cached_blocks_current_thread(&self) -> usize {
        self.controller
            .enter()
            .map_or(0, |access| access.view().0.count())
    }

    /// Synchronously clears local tickets and storage while keeping the registration.
    pub fn try_flush_current_thread(&self) -> Result<DrainReport, ContextError> {
        let access = self.controller.enter()?;
        let report = self.controller.retention().flush_all(access.view().0);
        if report.complete {
            Ok(report)
        } else {
            Err(ContextError::Quarantined)
        }
    }

    /// Number of blocks flushed. Zero does not prove successful reclamation.
    pub fn flush_current_thread(&self) -> usize {
        self.try_flush_current_thread()
            .map_or(0, |report| report.blocks)
    }

    /// Signals a new manual drain generation. Does not inspect or wait for peer tables.
    pub fn request_reclaim(&self) -> usize {
        self.controller.retention().request_reclaim()
    }

    /// Cooperatively responds to pressure or a manual reclaim, within a work bound.
    /// A release to the upstream may itself block. Idle owners must poll or retire.
    pub fn poll_current_thread(&self, budget: WorkBudget) -> Result<DrainReport, ContextError> {
        let access = self.controller.enter()?;
        let local = access.view().0;
        let report = self.controller.retention().poll(local, budget);
        if local.poisoned() {
            Err(ContextError::Quarantined)
        } else {
            Ok(report)
        }
    }

    /// Best-effort explicit refill; returns the successfully stored prefix.
    pub fn prefill_current_thread(
        &self,
        index: usize,
        limit: usize,
    ) -> Result<usize, ContextError> {
        if index >= C {
            return Err(ContextError::InvalidClass);
        }
        let access = self.controller.enter()?;
        Ok(self
            .controller
            .retention()
            .prefill(access.view().0, index, limit))
    }

    /// Individually sampled accounting and diagnostics. Not a transactional snapshot.
    pub fn snapshot(&self) -> CacheSnapshot<C> {
        self.controller.retention().snapshot()
    }

    #[cfg(feature = "managed-retire")]
    /// Explicitly detaches a quiescent table without returning the blocks yet.
    /// The caller must provide maintenance; this does not start a background worker.
    pub fn handoff_current_thread(&self) -> Result<(), ContextError> {
        self.controller.handoff()
    }

    #[cfg(feature = "managed-retire")]
    /// Inspects only control words, never calls the upstream, and takes at most one claim.
    pub fn reap_retired(&self, budget: ReapBudget) -> Result<ReapScan<A, C, S, P>, ContextError> {
        self.controller.reap(budget)
    }
}

// SAFETY: The immutable class table gives the same aligned payload on a hit or miss;
// bypass uses the same normalization. No cached block is lent to two customers.
unsafe impl<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    P: CacheMetadata,
    E: ClassInstrumentation<C>,
> Allocate for ThreadCache<A, C, S, P, E>
{
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let access = self.controller.enter().ok();
        self.controller.retention().allocate_instrumented(
            request,
            access.as_ref().map(Access::view),
            &self.events,
        )
    }
}

// SAFETY: C5 supplies the exact customer request and original pointer in this domain.
// Matching returns recover the original class base and request, never a foreign owner.
unsafe impl<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    P: CacheMetadata,
    E: ClassInstrumentation<C>,
> Release for ThreadCache<A, C, S, P, E>
{
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        let access = self.controller.enter().ok();
        // SAFETY: Caller guarantees the unique live allocation and exact original request.
        unsafe {
            self.controller.retention().release_instrumented(
                pointer,
                request,
                access.as_ref().map(Access::view),
                &self.events,
            )
        }
    }
}

impl<
    A: Release + Sync + Inspect + 'static,
    const C: usize,
    const S: usize,
    P: CacheMetadata,
    E: ClassInstrumentation<C>,
> Inspect for ThreadCache<A, C, S, P, E>
{
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        self.controller
            .retention()
            .inspect(output, parent, &self.events);
    }
}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, E: ClassInstrumentation<C>>
    ThreadCacheStorage<A, C, S, Unmetered, E>
{
    /// Validates and leases once. No implicit worker, key, heap or TLS registration.
    /// N limits contexts. S limits blocks plus credits per context per class. With
    /// no budget, the checked geometry alone bounds retained class storage.
    pub fn try_init_in<const N: usize>(
        &'static self,
        upstream: &'static A,
        classes: [ThreadCacheClass; C],
        registry: &'static OwnerRegistry<A, C, S, N>,
        budget: Option<CacheBudget<C>>,
        policy: CachePolicy,
    ) -> Result<&'static ThreadCache<A, C, S, Unmetered, E>, ThreadCacheInitError> {
        self.try_init_budgeted(
            upstream,
            registry,
            CacheConfig {
                classes,
                budget,
                policy,
            },
            Unmetered,
        )
    }
}
