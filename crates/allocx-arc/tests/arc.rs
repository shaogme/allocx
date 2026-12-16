#![cfg(target_has_atomic = "ptr")]

use core::{
    cell::Cell,
    ptr::{self, NonNull},
};

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc as StdArc, Barrier,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    vec::Vec,
};

use allocx_arc::{Arc, CyclicError, MakeMutError, Weak};
use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, RefCountError,
    Release, ReserveError, TryClone,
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

#[test]
fn cyclic_errors_recover_only_uncommitted_inputs_and_never_revive_weak_handles() {
    let exhausted = make_allocator(1024, 0);
    let allocator = make_allocator(1024, 2);
    let called = Cell::new(false);
    let attempt = Arc::try_new_cyclic_in(
        |_| {
            called.set(true);
            Ok::<_, ()>(17)
        },
        &exhausted,
    );
    let Err(CyclicError::Allocate(error)) = attempt else {
        panic!("reserve must fail");
    };
    let parts = error.into_parts();
    assert_eq!(
        parts.error,
        ReserveError::Alloc(AllocError::metadata_exhausted())
    );
    assert!(ptr::eq(parts.allocator, &exhausted));
    assert!(!called.get());
    let owner = Arc::try_new_cyclic_in(parts.value, &allocator).expect("retry initializer");
    assert!(called.get());
    assert_eq!(*owner, 17);
    drop(owner);

    let result = Arc::<PanicsOnDrop, _>::try_new_cyclic_in(
        |ticket| Err(ticket.try_clone().expect("escape in error")),
        &allocator,
    );
    let Err(CyclicError::Init(weak)) = result else {
        panic!("initializer should have failed");
    };
    assert_eq!((weak.strong_count(), weak.weak_count()), (0, 1));
    assert!(matches!(weak.try_upgrade(), Ok(None)));
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    drop(weak);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));

    let mut escaped = None;
    let panic = catch_unwind(AssertUnwindSafe(|| {
        let _ = Arc::<PanicsOnDrop, _>::try_new_cyclic_in::<_, ()>(
            |ticket| {
                escaped = Some(ticket.try_clone().expect("escape before panic"));
                panic!("initializer");
            },
            &allocator,
        );
    }));
    assert!(panic.is_err());
    let weak = escaped.expect("escaped");
    assert_eq!((weak.strong_count(), weak.weak_count()), (0, 1));
    assert!(matches!(weak.try_upgrade(), Ok(None)));
    drop(weak);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn cyclic_self_reference_stays_on_the_original_block_after_a_move() {
    #[repr(align(256))]
    struct Node<'a> {
        parent: Weak<Self, &'a ThreadSafeModelAllocator>,
        value: usize,
    }
    impl TryClone for Node<'_> {
        type Error = ();

        fn try_clone(&self) -> Result<Self, Self::Error> {
            Err(())
        }
    }

    let allocator = make_allocator(4096, 2);
    let mut owner = Arc::try_new_cyclic_in(
        |ticket| {
            assert_eq!((ticket.strong_count(), ticket.weak_count()), (0, 1));
            assert!(matches!(ticket.try_upgrade(), Ok(None)));
            Ok::<_, RefCountError>(Node {
                parent: ticket.try_clone()?,
                value: 7,
            })
        },
        &allocator,
    )
    .expect("initialize");
    assert_eq!((Arc::strong_count(&owner), Arc::weak_count(&owner)), (1, 1));
    assert_eq!(
        owner
            .parent
            .try_upgrade()
            .expect("count")
            .expect("live")
            .value,
        7
    );
    Arc::try_make_mut(&mut owner)
        .expect("move rather than copy")
        .value = 9;
    assert_eq!(owner.value, 9);
    assert!(matches!(owner.parent.try_upgrade(), Ok(None)));
    assert_eq!(Arc::weak_count(&owner), 0);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(2));
    drop(owner);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[derive(Debug, PartialEq)]
struct Value(Option<u8>);

impl TryClone for Value {
    type Error = u8;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        fn copy(n: u8) -> Value {
            assert_ne!(n, 0, "clone panic");
            Value(Some(n))
        }
        self.0.ok_or(13).map(copy)
    }
}

#[test]
fn cow_separates_domains_and_cleans_up_unpublished_copies_on_error_or_panic() {
    let source = make_allocator(1024, 1);
    let target = make_allocator(1024, 1);
    for n in [None, Some(0), Some(1)] {
        let mut owner = Arc::try_new_in(Value(n), &source).unwrap_or_else(|_| panic!("construct"));
        // Only one record: a unique owner must not try to reserve another block.
        Arc::try_make_mut(&mut owner).expect("in place");
        let peer = owner.try_clone().expect("keep old owner");
        let weak = owner.try_downgrade().expect("observer");
        assert_eq!(
            Arc::try_make_mut(&mut owner),
            Err(MakeMutError::Reserve(ReserveError::Alloc(
                AllocError::metadata_exhausted()
            )))
        );
        let result = catch_unwind(AssertUnwindSafe(|| {
            Arc::try_make_mut_in(&mut owner, &target).map(|value| value.0 = Some(88))
        }));
        match n {
            None => assert_eq!(result.expect("error"), Err(MakeMutError::Payload(13))),
            Some(0) => assert!(result.is_err()),
            Some(_) => assert_eq!(result.expect("copy"), Ok(())),
        }
        if n == Some(1) {
            assert_eq!(owner.0, Some(88));
            assert_eq!(target.inspect_stats().live_blocks(), Some(1));
        } else {
            assert!(ptr::eq(owner.get(), peer.get()));
            assert_eq!(target.inspect_stats().live_blocks(), Some(0));
        }
        assert_eq!(peer.0, n);
        assert_eq!(weak.try_upgrade().expect("count").expect("live").0, n);
        drop(owner);
        drop(peer);
        drop(weak);
        assert_eq!(source.inspect_stats().live_blocks(), Some(0));
        assert_eq!(target.inspect_stats().live_blocks(), Some(0));
    }
}

#[test]
fn cow_explicit_domain_still_supports_send_but_not_sync_allocators() {
    struct SendOnly<'a>(&'a ThreadSafeModelAllocator, Cell<usize>);

    // SAFETY: Accounting stays local to each handle. All storage is provided by the model.
    unsafe impl Allocate for SendOnly<'_> {
        fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
            self.1.set(self.1.get() + 1);
            self.0.try_allocate(request)
        }
    }
    // SAFETY: Exact requests are forwarded to their original domain.
    unsafe impl Release for SendOnly<'_> {
        unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
            // SAFETY: The caller owns this live block with the original request.
            unsafe { self.0.release(ptr, request) };
        }
    }

    assert_send_sync::<Arc<Value, SendOnly<'_>>>();
    assert_send_sync::<Weak<Value, SendOnly<'_>>>();
    let allocator = make_allocator(1024, 2);
    let handle = || SendOnly(&allocator, Cell::new(0));
    let mut owner =
        Arc::try_new_in(Value(Some(7)), handle()).unwrap_or_else(|_| panic!("construct"));
    let peer = owner.try_clone().expect("peer");
    thread::scope(|scope| {
        let observer = scope.spawn(move || {
            let weak = peer.try_downgrade().expect("downgrade");
            drop(peer);
            weak.try_upgrade().expect("upgrade")
        });
        Arc::try_make_mut_in(&mut owner, handle())
            .expect("exclusive")
            .0 = Some(8);
        if let Some(old) = observer.join().expect("observer") {
            assert_eq!(old.0, Some(7));
        }
    });
    assert_eq!(owner.0, Some(8));
    drop(owner);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn cyclic_publication_and_drop_cross_thread_boundaries() {
    let allocator = make_allocator(1024, 2);
    let drops = AtomicUsize::new(0);
    let allocator_drops = AtomicUsize::new(0);
    thread::scope(|scope| {
        let mut escaped = None;
        let observed = &drops;
        let handle = CountingAllocator {
            inner: &allocator,
            drops: &allocator_drops,
        };
        let owner = Arc::try_new_cyclic_in(
            |ticket: &Weak<DropCount<'_>, CountingAllocator<'_>>| {
                let weak = ticket.try_clone()?;
                scope.spawn(move || {
                    if let Some(old) = weak.try_upgrade().expect("count") {
                        assert!(ptr::eq(old.0, observed));
                    }
                });
                escaped = Some(ticket.try_clone()?);
                Ok::<_, RefCountError>(DropCount(&drops))
            },
            handle,
        )
        .expect("construct");
        let weak = escaped.expect("escaped");
        drop(owner);
        assert_eq!(allocator_drops.load(Ordering::SeqCst), 0);
        scope.spawn(move || drop(weak));
    });
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(allocator_drops.load(Ordering::SeqCst), 1);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}
