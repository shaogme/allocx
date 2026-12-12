#![cfg(target_has_atomic = "ptr")]

use core::ptr::NonNull;

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc as StdArc, Barrier,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    vec::Vec,
};

use allocx_arc::Arc;
use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, Release,
    ReserveError,
};
use allocx_testkit::{InspectStatsExt, ModelAllocator, ModelConfig};

struct ThreadSafeModelAllocator(ModelAllocator);

// SAFETY: ModelAllocator's mutable accounting is protected by its mutex, and the backing pointer
// and configuration are immutable after construction.
unsafe impl Send for ThreadSafeModelAllocator {}

// SAFETY: Allocation, release, and statistics synchronize through ModelAllocator's mutex; its
// backing pointer is only used as an immutable base address for disjoint allocations.
unsafe impl Sync for ThreadSafeModelAllocator {}

// SAFETY: This wrapper forwards the ModelAllocator allocation guarantees unchanged.
unsafe impl Allocate for ThreadSafeModelAllocator {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.0.try_allocate(request)
    }
}

// SAFETY: This wrapper forwards each exact live allocation to the same synchronized domain.
unsafe impl Release for ThreadSafeModelAllocator {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller's Release contract applies unchanged to the wrapped allocator.
        unsafe { self.0.release(ptr, request) };
    }
}

impl Inspect for ThreadSafeModelAllocator {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        self.0.inspect(output, parent);
    }
}

struct CountingAllocator<'a> {
    inner: &'a ThreadSafeModelAllocator,
    drops: &'a AtomicUsize,
}

impl Drop for CountingAllocator<'_> {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

// SAFETY: Allocation requests are forwarded unchanged to the synchronized model allocator.
unsafe impl Allocate for CountingAllocator<'_> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.inner.try_allocate(request)
    }
}

// SAFETY: Every block is released once in the same wrapped allocation domain.
unsafe impl Release for CountingAllocator<'_> {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller's exact block and ownership guarantees apply to the wrapped allocator.
        unsafe { self.inner.release(ptr, request) };
    }
}

struct DropCount<'a>(&'a AtomicUsize);

impl Drop for DropCount<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct PanicsOnDrop;

impl Drop for PanicsOnDrop {
    fn drop(&mut self) {
        panic!("expected destructor panic");
    }
}

#[repr(align(256))]
struct OverAligned(u8);

static ZERO_SIZED_DROPS: AtomicUsize = AtomicUsize::new(0);

struct ZeroSizedDrop;

impl Drop for ZeroSizedDrop {
    fn drop(&mut self) {
        ZERO_SIZED_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

fn make_allocator(region_bytes: usize, max_metadata_records: usize) -> ThreadSafeModelAllocator {
    match ModelAllocator::new(ModelConfig {
        region_bytes,
        max_alignment: 512,
        max_metadata_records,
    }) {
        Ok(allocator) => ThreadSafeModelAllocator(allocator),
        Err(_) => panic!("the model allocator configuration must be valid"),
    }
}

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn single_thread_model_confirms_control_block_lifetime_transitions() {
    let allocator = make_allocator(1024, 8);
    let drops = AtomicUsize::new(0);
    let allocator_drops = AtomicUsize::new(0);
    let allocator_handle = CountingAllocator {
        inner: &allocator,
        drops: &allocator_drops,
    };
    let owner = Arc::try_new_in(DropCount(&drops), allocator_handle)
        .unwrap_or_else(|_| panic!("the payload must fit"));
    let weak = owner
        .try_downgrade()
        .unwrap_or_else(|_| panic!("the weak count must fit"));
    let clone = owner
        .try_clone()
        .unwrap_or_else(|_| panic!("the strong count must fit"));

    assert_eq!(Arc::strong_count(&owner), 2);
    assert_eq!(Arc::weak_count(&owner), 1);
    drop(clone);
    assert_eq!(Arc::strong_count(&owner), 1);

    drop(owner);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(weak.strong_count(), 0);
    assert_eq!(weak.weak_count(), 1);
    assert!(weak.try_upgrade().is_ok_and(|owner| owner.is_none()));
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    assert_eq!(allocator_drops.load(Ordering::SeqCst), 0);

    drop(weak);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
    assert_eq!(allocator_drops.load(Ordering::SeqCst), 1);
}

#[test]
fn try_unwrap_transfers_payload_and_preserves_weak_control_block() {
    let allocator = make_allocator(1024, 8);
    let drops = AtomicUsize::new(0);
    let owner = Arc::try_new_in(DropCount(&drops), &allocator)
        .unwrap_or_else(|_| panic!("the payload must fit"));
    let weak = owner
        .try_downgrade()
        .unwrap_or_else(|_| panic!("the weak count must fit"));
    let clone = owner
        .try_clone()
        .unwrap_or_else(|_| panic!("the strong count must fit"));

    let owner = match Arc::try_unwrap(owner) {
        Ok(_) => panic!("multiple strong owners must prevent unwrapping"),
        Err(owner) => owner,
    };
    assert_eq!(Arc::strong_count(&owner), 2);
    drop(clone);

    let value =
        Arc::try_unwrap(owner).unwrap_or_else(|_| panic!("the sole strong owner must unwrap"));
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    assert_eq!(weak.strong_count(), 0);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    drop(value);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    drop(weak);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn over_aligned_and_zero_sized_payloads_use_the_control_block_lifetime() {
    let allocator = make_allocator(1024, 8);
    let aligned = Arc::try_new_in(OverAligned(41), &allocator)
        .unwrap_or_else(|_| panic!("the aligned payload must fit"));
    assert_eq!(aligned.0, 41);
    assert_eq!((&*aligned as *const OverAligned as usize) % 256, 0);
    drop(aligned);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));

    ZERO_SIZED_DROPS.store(0, Ordering::SeqCst);
    let owner = Arc::try_new_in(ZeroSizedDrop, &allocator)
        .unwrap_or_else(|_| panic!("the zero-sized payload control block must fit"));
    let weak = owner
        .try_downgrade()
        .unwrap_or_else(|_| panic!("the weak count must fit"));
    drop(owner);
    assert_eq!(ZERO_SIZED_DROPS.load(Ordering::SeqCst), 1);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    drop(weak);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn failed_construction_returns_value_and_allocator() {
    let allocator = make_allocator(1024, 0);
    let allocator_drops = AtomicUsize::new(0);
    let allocator_handle = CountingAllocator {
        inner: &allocator,
        drops: &allocator_drops,
    };
    let error = match Arc::try_new_in(23_u64, allocator_handle) {
        Ok(_) => panic!("the empty metadata table must reject allocation"),
        Err(error) => error,
    };
    assert_eq!(
        error.error(),
        ReserveError::Alloc(AllocError::metadata_exhausted())
    );
    let parts = error.into_parts();
    assert_eq!(parts.value, 23);
    assert_eq!(parts.allocator.inner.inspect_stats().live_blocks(), Some(0));
    drop(parts.allocator);
    assert_eq!(allocator_drops.load(Ordering::SeqCst), 1);
}

#[test]
fn payload_drop_panic_still_retires_the_implicit_weak_once() {
    let allocator = make_allocator(1024, 8);
    let owner = Arc::try_new_in(PanicsOnDrop, &allocator)
        .unwrap_or_else(|_| panic!("the panic probe must fit"));
    let weak = owner
        .try_downgrade()
        .unwrap_or_else(|_| panic!("the weak count must fit"));

    let result = catch_unwind(AssertUnwindSafe(|| drop(owner)));
    assert!(result.is_err());
    assert_eq!(weak.strong_count(), 0);
    assert!(weak.try_upgrade().is_ok_and(|owner| owner.is_none()));
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    drop(weak);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn payload_drop_panic_without_explicit_weak_releases_the_control_block() {
    let allocator = make_allocator(1024, 8);
    let allocator_drops = AtomicUsize::new(0);
    let allocator_handle = CountingAllocator {
        inner: &allocator,
        drops: &allocator_drops,
    };
    let owner = Arc::try_new_in(PanicsOnDrop, allocator_handle)
        .unwrap_or_else(|_| panic!("the panic probe must fit"));

    let result = catch_unwind(AssertUnwindSafe(|| drop(owner)));
    assert!(result.is_err());
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
    assert_eq!(allocator_drops.load(Ordering::SeqCst), 1);
}

#[test]
fn pointer_atomic_target_has_the_promised_send_sync_bounds() {
    assert_send_sync::<Arc<usize, &ThreadSafeModelAllocator>>();
}

#[test]
fn concurrent_upgrade_races_with_last_strong_and_releases_once() {
    const STRONG_WORKERS: usize = 3;
    const WEAK_WORKERS: usize = 4;
    const ITERATIONS: usize = 2048;

    let allocator = make_allocator(4096, 16);
    let drops = AtomicUsize::new(0);
    let owner = Arc::try_new_in(DropCount(&drops), &allocator)
        .unwrap_or_else(|_| panic!("the payload must fit"));
    let weak = owner
        .try_downgrade()
        .unwrap_or_else(|_| panic!("the weak count must fit"));
    let mut strong_owners = Vec::new();
    let mut weak_owners = Vec::new();
    for _ in 0..STRONG_WORKERS {
        strong_owners.push(
            owner
                .try_clone()
                .unwrap_or_else(|_| panic!("the strong count must fit")),
        );
    }
    for _ in 0..WEAK_WORKERS {
        weak_owners.push(
            weak.try_clone()
                .unwrap_or_else(|_| panic!("the weak count must fit")),
        );
    }
    let barrier = StdArc::new(Barrier::new(1 + STRONG_WORKERS + WEAK_WORKERS));

    thread::scope(|scope| {
        let owner_barrier = StdArc::clone(&barrier);
        scope.spawn(move || {
            owner_barrier.wait();
            for _ in 0..ITERATIONS {
                thread::yield_now();
            }
            drop(owner);
        });

        for strong in strong_owners {
            let worker_barrier = StdArc::clone(&barrier);
            scope.spawn(move || {
                worker_barrier.wait();
                for _ in 0..ITERATIONS {
                    let clone = strong
                        .try_clone()
                        .unwrap_or_else(|_| panic!("the strong count must fit"));
                    drop(clone);
                }
                drop(strong);
            });
        }

        for weak_owner in weak_owners {
            let worker_barrier = StdArc::clone(&barrier);
            scope.spawn(move || {
                worker_barrier.wait();
                for _ in 0..ITERATIONS {
                    if let Ok(Some(upgraded)) = weak_owner.try_upgrade() {
                        drop(upgraded);
                    }
                }
                drop(weak_owner);
            });
        }
    });

    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(weak.strong_count(), 0);
    assert!(weak.try_upgrade().is_ok_and(|owner| owner.is_none()));
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    drop(weak);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[cfg(feature = "panic-api")]
#[test]
fn panic_api_clones_and_upgrades_without_cloning_the_payload() {
    let allocator = make_allocator(1024, 8);
    let owner =
        Arc::try_new_in(17_u64, &allocator).unwrap_or_else(|_| panic!("the payload must fit"));
    let clone = owner.clone();
    let weak = Arc::downgrade(&owner);
    let weak_clone = weak.clone();

    assert_eq!(Arc::strong_count(&owner), 2);
    assert_eq!(Arc::weak_count(&owner), 2);
    let upgraded = weak
        .upgrade()
        .unwrap_or_else(|| panic!("the owner is live"));
    assert_eq!(*upgraded, 17);
    drop(upgraded);
    drop(weak_clone);
    drop(weak);
    drop(clone);
    drop(owner);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}
