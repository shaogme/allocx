//! Process-lifetime TLS keys. Only verify and metrics use the independent
//! upstream ledger; timing forwards directly to the same System adapter.

use std::{
    alloc::Layout,
    io::{Error, Result as IoResult},
    process::abort,
    sync::{Mutex, MutexGuard, PoisonError},
};

use allocx_bench::HostSystem;
use allocx_cache::{
    CacheBudget, CacheConfig, CachePolicy, CacheSnapshot, OwnerRegistry, ThreadCache,
    ThreadCacheClass, ThreadCacheStorage,
};
use allocx_core::{AllocError, AllocGoal, AllocRequest, Allocate, LiveBlock, Release};

const OWNERS: usize = 16;
const SLOTS: usize = 16;
const LIMIT: CacheBudget<2> = CacheBudget::new(98_304, [24_576, 73_728], 49_152, 86_016);

pub(super) struct Contract;

impl Contract {
    pub(super) const fn owners() -> usize {
        OWNERS
    }

    pub(super) const fn slots() -> usize {
        SLOTS
    }

    pub(super) const fn limit() -> CacheBudget<2> {
        LIMIT
    }

    pub(super) fn require(ok: bool, reason: &'static str) -> IoResult<()> {
        if ok {
            Ok(())
        } else {
            Err(Error::other(reason))
        }
    }
}

fn classes() -> [ThreadCacheClass; 2] {
    [64, 256].map(|size| {
        ThreadCacheClass::try_new(Layout::from_size_align(size, 16).expect("class layout"))
            .expect("nonempty class")
    })
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Policy {
    Single,
    Credits,
    Refill,
}

impl Policy {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Single => "ticket1",
            Self::Credits => "credit8",
            Self::Refill => "credit8.refill7",
        }
    }

    fn build(self) -> CachePolicy {
        let policy = CachePolicy::default()
            .with_credit_batch(if self == Self::Single { 1 } else { 8 })
            .with_refill(if self == Self::Refill { 7 } else { 0 })
            .with_flush_batch(2);
        #[cfg(feature = "managed-retire")]
        let policy = policy.with_managed(true);
        policy
    }
}

struct Ledger {
    live: Vec<(usize, AllocRequest)>,
    allocations: usize,
    releases: usize,
}

pub(super) struct Host<const AUDIT: bool>(Mutex<Ledger>);

impl<const AUDIT: bool> Host<AUDIT> {
    fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

// SAFETY: Return the original System pointer for the unmodified request.
// Ledger addresses identify live entries only and are never used to form pointers.
unsafe impl<const AUDIT: bool> Allocate for Host<AUDIT> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        let ptr = HostSystem.try_allocate(goal)?;
        if AUDIT {
            let mut ledger = self.ledger();
            ledger.live.push((ptr.pointer().addr().get(), request));
            ledger.allocations += 1;
        }
        Ok(ptr)
    }
}

// SAFETY: All releases forward the original live base and exact request. The
// audit never grows storage or unwinds on release, including in the TLS callback.
unsafe impl<const AUDIT: bool> Release for Host<AUDIT> {
    unsafe fn release(&self, pointer: LiveBlock) {
        let request = pointer.request();
        if AUDIT {
            let mut ledger = self.ledger();
            let entry = (pointer.pointer().addr().get(), request);
            let Some(index) = ledger.live.iter().position(|row| *row == entry) else {
                abort(); // Wrong domain, base, size, alignment, or double return.
            };
            ledger.live.swap_remove(index);
            ledger.releases = ledger.releases.wrapping_add(1);
        }
        // SAFETY: Unique ownership from the same ThreadCache and System endpoint.
        unsafe { HostSystem.release(pointer) }
    }
}

pub(super) type Cache<const AUDIT: bool> = ThreadCache<Host<AUDIT>, 2, { Contract::slots() }>;

type Storage<const AUDIT: bool> = ThreadCacheStorage<Host<AUDIT>, 2, { Contract::slots() }>;

pub(super) struct Snapshot {
    pub state: CacheSnapshot<2>,
    pub allocations: usize,
    pub releases: usize,
}

pub(super) struct Instance<const AUDIT: bool, const N: usize = { Contract::owners() }> {
    host: Host<AUDIT>,
    storage: Storage<AUDIT>,
    registry: OwnerRegistry<Host<AUDIT>, 2, { Contract::slots() }, N>,
}

impl<const AUDIT: bool, const N: usize> Instance<AUDIT, N> {
    pub(super) const fn new() -> Self {
        Self {
            host: Host(Mutex::new(Ledger {
                live: Vec::new(),
                allocations: 0,
                releases: 0,
            })),
            storage: Storage::new(),
            registry: OwnerRegistry::new(),
        }
    }

    pub(super) fn init(&'static self, policy: Policy) -> IoResult<()> {
        let cache = self
            .storage
            .try_init_in(
                &self.host,
                &self.registry,
                CacheConfig {
                    classes: classes(),
                    budget: Some(Contract::limit()),
                    policy: policy.build(),
                },
            )
            .map_err(Error::other)?;
        // Publish the key once, not as a racing side-effect of first registration.
        let first = cache.try_register_current_thread().map_err(Error::other)?;
        Contract::require(first.created, "TLS key was not fresh")?;
        let report = cache.retire_current_thread().map_err(Error::other)?;
        Contract::require(
            report.complete && report.blocks == 0,
            "unexpected primer state",
        )
    }

    pub(super) fn cache(&'static self) -> &'static Cache<AUDIT> {
        self.storage.get().expect("initialized process fixture")
    }

    pub(super) fn snapshot(&'static self) -> IoResult<Snapshot> {
        let state = self.cache().snapshot();
        Contract::require(
            !state.faulted
                && !state.saturated
                && state.quarantined_slots == 0
                && state.quarantined_blocks == 0
                && state.exhausted_slots == 0
                && state.returning_bytes == 0,
            "cache did not quiesce cleanly",
        )?;
        let storage = classes().map(|c| c.storage_request());
        let bytes = storage.map(|r| r.layout().size());
        let charged = state.retained_bytes + state.credit_bytes;
        Contract::require(
            state.charged_bytes == Some(charged)
                && charged <= Contract::limit().block_bytes()
                && state.class_charged.iter().sum::<usize>() == charged
                && (0..2).all(|i| {
                    let used = state.class_charged[i];
                    used <= Contract::limit().class_bytes()[i]
                        && used.is_multiple_of(bytes[i])
                        && state.cached_blocks[i] * bytes[i] <= used
                })
                && state.cached_blocks[0] * bytes[0] + state.cached_blocks[1] * bytes[1]
                    == state.retained_bytes,
            "ticket or class imbalance",
        )?;
        let ledger = self.host.ledger();
        if AUDIT {
            Contract::require(
                ledger.allocations == ledger.releases + ledger.live.len()
                    && ledger.live.len() == state.cached_blocks.iter().sum::<usize>()
                    && (0..2).all(|i| {
                        ledger.live.iter().filter(|(_, r)| *r == storage[i]).count()
                            == state.cached_blocks[i]
                    }),
                "upstream inventory differs from cached class requests",
            )?;
        }
        Ok(Snapshot {
            state,
            allocations: ledger.allocations,
            releases: ledger.releases,
        })
    }

    pub(super) fn empty(&'static self) -> IoResult<Snapshot> {
        let s = self.snapshot()?;
        Contract::require(
            s.state.charged_bytes == Some(0) && !s.state.pressure && s.allocations == s.releases,
            "retirement left outstanding cache or upstream storage",
        )?;
        Ok(s)
    }
}
