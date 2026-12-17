#![cfg(feature = "owner-table")]

use std::{
    alloc::{Layout, alloc, dealloc},
    mem::size_of_val,
    num::NonZeroUsize,
    ptr::NonNull,
    sync::atomic::{AtomicPtr, AtomicUsize, Ordering},
    thread,
};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, BudgetAxis, BudgetCut, BudgetError, LiveBlock,
    Metadata, Release, ResizeRange,
};
use allocx_quota::{Book, BudgetLimits};
use allocx_shard::{Bucket, ConfigError, FixedHome, ProbePolicy, ShardedAllocator};
use allocx_testkit::{
    FaultInjectingAllocator, ModelAllocator, ModelConfig, TraceEvent, TracingAllocator,
};

const HOME: FixedHome = FixedHome::new(0);
const RING: ProbePolicy = ProbePolicy::ProbeExhausted { attempts: 2 };

fn req(size: usize, align: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(size, align).expect("layout")).expect("nonzero")
}

fn model() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 8192,
        max_alignment: 128,
        max_metadata_records: 16,
    })
    .expect("fixed test model")
}

#[test]
fn rejects_empty_buckets_and_empty_directory() {
    let mut empty = [];
    // SAFETY: One private model with no aliases; empty table rejected.
    let error = unsafe {
        ShardedAllocator::try_table(
            [model()],
            &mut empty as &mut [Bucket<4>],
            HOME,
            ProbePolicy::OnlyHome,
        )
    }
    .err()
    .expect("no buckets");
    assert_eq!(error.cause(), ConfigError::InvalidTable);
    let mut buckets = [Bucket::<0>::new()];
    // SAFETY: The same private model was returned intact.
    let error = unsafe {
        ShardedAllocator::try_table(
            error.into_parts().0,
            &mut buckets,
            HOME,
            ProbePolicy::OnlyHome,
        )
    }
    .err()
    .expect("no slots");
    assert_eq!(error.cause(), ConfigError::InvalidTable);
}

#[test]
fn full_bucket_rolls_back_once_preserves_earlier_failures_and_blocks_resize() {
    let first = TracingAllocator::new(
        FaultInjectingAllocator::new(model(), NonZeroUsize::new(2)),
        10,
    )
    .expect("trace");
    let second =
        TracingAllocator::new(FaultInjectingAllocator::new(model(), None), 10).expect("trace");
    let mut buckets = [Bucket::<1>::new()];
    let old = req(8, 8);
    let new = req(32, 32);
    {
        // SAFETY: Disjoint private models with immutable forwarding layers.
        let root =
            unsafe { ShardedAllocator::try_table([&first, &second], &mut buckets, HOME, RING) }
                .expect("directory");
        let mut ptr = root.try_allocate(old.exact()).expect("published");
        // SAFETY: The unique aligned block holds this u64.
        unsafe { ptr.pointer().cast::<u64>().write(0x1234) };
        let mapping = [ResizeRange {
            source_offset: 0,
            destination_offset: 0,
            len: 8,
        }];
        // SAFETY: Initialized u64 preserved in a properly aligned destination.
        let failed = unsafe { root.try_resize(&mut ptr, new.exact(), &mapping) };
        assert_eq!(
            failed,
            Err(AllocError::metadata_exhausted().with_prior(AllocError::exhausted()))
        );
        assert_eq!(
            root.try_allocate(new.exact()).err(),
            Some(AllocError::metadata_exhausted())
        );
        // SAFETY: Neither failed publication could invalidate the old entry.
        unsafe {
            assert_eq!(ptr.pointer().cast::<u64>().read(), 0x1234);
            root.lane(1).expect("other").release(ptr);
        }
    }
    let a = first.try_snapshot().expect("trace");
    let b = second.try_snapshot().expect("trace");
    assert!(!a.overflowed && !b.overflowed);
    assert_eq!(a.events.len(), 5);
    assert_eq!(b.events.len(), 2);
    for events in [&a.events[2..4], &b.events[..]] {
        assert!(
            matches!(events[0], TraceEvent::Allocate { request, result: Ok(()), .. } if request == new)
        );
        assert!(matches!(events[1], TraceEvent::Release { request, .. } if request == new));
    }
    assert!(matches!(a.events[4], TraceEvent::Release { request, .. } if request == old));
    // SAFETY: Both models are quiescent; the directory is empty again.
    let _next = unsafe { ShardedAllocator::try_table([&first, &second], &mut buckets, HOME, RING) }
        .expect("all records consumed");
}

#[derive(Default)]
struct Dynamic {
    live: AtomicUsize,
}

// SAFETY: Independent calls to the system allocator with exact nonzero
// layouts yield globally disjoint blocks, even across Dynamic instances.
unsafe impl Allocate for Dynamic {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        // SAFETY: Core validates Layout and rejects zero size.
        let raw = unsafe { alloc(*request.layout()) };
        let block = NonNull::new(raw).ok_or_else(AllocError::exhausted)?;
        self.live.fetch_add(1, Ordering::Relaxed);
        // SAFETY: Exclusive host allocation covering the exact layout.
        Ok(unsafe { LiveBlock::issue(block, goal, request.layout().size()) })
    }
}

// SAFETY: No deferred ownership, payload aliases or allocator replacement.
unsafe impl Release for Dynamic {
    unsafe fn release(&self, block: LiveBlock) {
        let request = block.request();
        let ptr = block.pointer();
        // SAFETY: Same exact request for this unique system allocation.
        unsafe { dealloc(ptr.as_ptr(), *request.layout()) };
        self.live.fetch_sub(1, Ordering::Relaxed);
    }
}

#[test]
fn dynamic_registration_and_cross_shard_resize_use_real_system_blocks() {
    let endpoints = [Dynamic::default(), Dynamic::default()];
    let mut buckets = [const { Bucket::<2>::new() }; 7];
    // SAFETY: The system allocator provides global separation. The endpoint
    // references cannot replace or mutate another domain's state.
    let root =
        unsafe { ShardedAllocator::try_table(endpoints.each_ref(), &mut buckets, HOME, RING) }
            .expect("directory");
    let old = req(33, 64);
    let new = req(65, 256);
    for _ in 0..if cfg!(miri) { 4 } else { 128 } {
        let mut ptr = root.try_allocate(old.exact()).expect("first");
        // SAFETY: Raw byte write stays in bounds. The payload is then moved
        // from the sole live source into a distinct initialized range.
        unsafe {
            ptr.pointer().write_bytes(9, 33);
            root.lane(1)
                .expect("other")
                .try_resize(
                    &mut ptr,
                    new.exact(),
                    &[ResizeRange {
                        source_offset: 0,
                        destination_offset: 32,
                        len: 33,
                    }],
                )
                .expect("relocated");
            assert_eq!(endpoints[0].live.load(Ordering::Relaxed), 0);
            assert_eq!(endpoints[1].live.load(Ordering::Relaxed), 1);
            assert_eq!(ptr.pointer().add(32).cast::<[u8; 33]>().read(), [9; 33]);
            root.release(ptr);
        }
        assert_eq!(endpoints[1].live.load(Ordering::Relaxed), 0);
    }
}

struct Transfer(LiveBlock);

// SAFETY: Only a single u8 lease from the shared test gate is transferred.
unsafe impl Send for Transfer {}

impl Transfer {
    fn into_block(self) -> LiveBlock {
        self.0
    }
}

struct Gate {
    ptr: AtomicPtr<u8>,
    active: AtomicUsize,
    stage: AtomicUsize,
    failures: AtomicUsize,
}

struct Reusing<'a> {
    gate: &'a Gate,
    id: usize,
}

// SAFETY: Both endpoints acquire the same exclusive one-byte lease via
// CAS. The backing stays live for the scoped test and is never accessed
// without a successful claim.
unsafe impl Allocate for Reusing<'_> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        if *request.layout() != Layout::new::<u8>() {
            return Err(AllocError::unsupported_layout());
        }
        self.gate
            .active
            .compare_exchange(0, self.id, Ordering::AcqRel, Ordering::Relaxed)
            .map_err(|_| AllocError::exhausted())?;
        let p = NonNull::new(self.gate.ptr.load(Ordering::Relaxed))
            .ok_or_else(AllocError::corrupt_state)?;
        // SAFETY: The exclusive one-byte lease is claimed by this issuer.
        Ok(unsafe { LiveBlock::issue(p, goal, 1) })
    }
}

// SAFETY: Atomically return a claimed slot once. A delayed return never
// touches that storage again, even if ownership migrated in the meantime.
unsafe impl Release for Reusing<'_> {
    unsafe fn release(&self, block: LiveBlock) {
        let request = block.request();
        let ptr = block.pointer();
        if self.gate.ptr.load(Ordering::Relaxed) != ptr.as_ptr()
            || *request.layout() != Layout::new::<u8>()
            || self
                .gate
                .active
                .compare_exchange(self.id, 0, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
        {
            self.gate.failures.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if self.id == 1 {
            self.gate.stage.store(1, Ordering::Release);
            while self.gate.stage.load(Ordering::Acquire) == 1 {
                thread::yield_now();
            }
        }
    }
}

#[test]
fn old_release_returns_after_immediate_reuse_by_a_different_shard() {
    let mut byte = 0_u8;
    let gate = Gate {
        ptr: AtomicPtr::new(&mut byte),
        active: AtomicUsize::new(0),
        stage: AtomicUsize::new(0),
        failures: AtomicUsize::new(0),
    };
    let endpoints = [
        Reusing { gate: &gate, id: 1 },
        Reusing { gate: &gate, id: 2 },
    ];
    let mut buckets = [Bucket::<1>::new()];
    // SAFETY: CAS enforces global exclusivity; no address is reused until
    // the original endpoint relinquishes all access to the byte.
    let root =
        unsafe { ShardedAllocator::try_table(endpoints, &mut buckets, HOME, RING) }.expect("table");
    let request = req(1, 1);
    let first = root.try_allocate(request.exact()).expect("first");
    let addr = first.pointer();
    let transfer = Transfer(first);
    let second = thread::scope(|scope| {
        let shared = &root;
        scope.spawn(move || {
            let owned = transfer.into_block();
            // SAFETY: The sender handed this allocation over exactly once.
            unsafe { shared.lane(1).expect("lane").release(owned) };
        });
        while gate.stage.load(Ordering::Acquire) != 1 {
            thread::yield_now();
        }
        let result = root.lane(1).expect("lane").try_allocate(request.exact());
        gate.stage.store(2, Ordering::Release);
        result.expect("publish same address before old release returns")
    });
    assert_eq!(second.pointer(), addr);
    assert_eq!(gate.active.load(Ordering::Acquire), 2);
    // SAFETY: Only the new pointer is used, and its registration must survive.
    unsafe { root.release(second) };
    assert_eq!(gate.active.load(Ordering::Acquire), 0);
    assert_eq!(gate.failures.load(Ordering::Relaxed), 0);
}

#[test]
fn budgeted_table_binds_the_entire_slice_independently_of_record_count() {
    let mut buckets = [const { Bucket::<2>::new() }; 5];
    let bytes = size_of_val(&buckets[..]);
    let too_small = Book::<1>::new(BudgetLimits::unlimited().with_metadata(bytes - 1));
    let port = too_small.bind::<Metadata>().expect("directory port");
    // SAFETY: Independent private models and an exclusively borrowed directory.
    let error = unsafe {
        ShardedAllocator::try_budgeted_table([model(), model()], &mut buckets, HOME, RING, &port)
    }
    .err()
    .expect("binding denied");
    assert_eq!(
        error.cause(),
        ConfigError::TableBudget(BudgetError::Limit {
            cut: BudgetCut::Metadata,
            axis: BudgetAxis::Metadata,
            requested: bytes,
            available: bytes - 1,
        })
    );
    assert_eq!(too_small.snapshot().metadata().charged, 0);
    let book = Book::<1>::new(BudgetLimits::unlimited().with_metadata(bytes));
    let port = book.bind::<Metadata>().expect("directory port");
    // SAFETY: Neither model could publish any allocation during failed setup.
    let root = unsafe {
        ShardedAllocator::try_budgeted_table(error.into_parts().0, &mut buckets, HOME, RING, &port)
    }
    .expect("whole slice");
    assert_eq!(book.snapshot().metadata().held, bytes);
    let seq = book.snapshot().sequence();
    let r = req(4, 4);
    let block = root.try_allocate(r.exact()).expect("registered");
    // SAFETY: This is the only owner, with the exact original request.
    unsafe { root.lane(1).expect("other lane").release(block) };
    assert_eq!(book.snapshot().sequence(), seq);
    book.stop_admission();
    drop(root);
    assert!(book.is_drained());
}

#[test]
fn budgeted_table_record_exhaustion_rolls_back_without_releasing_the_binding() {
    let mut buckets = [Bucket::<1>::new()];
    let bytes = size_of_val(&buckets[..]);
    let book = Book::<1>::new(BudgetLimits::unlimited());
    let port = book.bind::<Metadata>().expect("directory port");
    // SAFETY: The private model has no aliases and is disjoint from the buckets.
    let root = unsafe {
        ShardedAllocator::try_budgeted_table(
            [model()],
            &mut buckets,
            HOME,
            ProbePolicy::OnlyHome,
            &port,
        )
    }
    .expect("first binding");
    let r = req(1, 1);
    let first = root.try_allocate(r.exact()).expect("registered");
    assert_eq!(
        root.try_allocate(r.exact()).err(),
        Some(AllocError::metadata_exhausted())
    );
    assert_eq!(book.snapshot().metadata().charged, bytes);
    // SAFETY: Only the first owner was published and its record is intact.
    unsafe { root.release(first) };
    drop(root);
    assert_eq!(book.snapshot().metadata().charged, 0);
    assert!(!book.snapshot().corrupt());
}
