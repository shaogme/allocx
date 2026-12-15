#![cfg(feature = "pools")]

use std::{
    alloc::Layout,
    mem::MaybeUninit,
    ptr::NonNull,
    sync::{atomic::AtomicPtr, mpsc::sync_channel},
    thread,
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, Domain, InspectOutput, Release, TrimReport,
    prove_same_domain,
};
use allocx_shard::{BuddyPool, FixedHome, FixedPools, PoolError, ProbePolicy};
use allocx_slab::SlabOptions;
use allocx_testkit::{AllocatorFactory, ConformanceOptions, ConformanceRunner};

const ROOT: usize = 65536;
const HOME: FixedHome = FixedHome::new(0);
const RING: ProbePolicy = ProbePolicy::ProbeExhausted { attempts: 3 };
const SLAB: SlabOptions = SlabOptions {
    slot_size: 48,
    slot_align: 16,
    slab_size: 4096,
};

struct Factory<'a>(Option<&'a mut [MaybeUninit<u8>]>);

impl<'a> AllocatorFactory for Factory<'a> {
    type Allocator = BuddyPool<'a, 3>;

    fn create(&mut self) -> Result<Self::Allocator, AllocError> {
        let bytes = self.0.take().ok_or_else(AllocError::corrupt_state)?;
        FixedPools::try_buddy(bytes, HOME, RING).map_err(|_| AllocError::exhausted())
    }

    fn supports(&self, layout: Layout) -> bool {
        layout.size() <= ROOT && layout.align() <= ROOT
    }
}

fn req(size: usize, align: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(size, align).expect("layout")).expect("nonzero")
}

#[test]
fn buddy_factory_conforms_to_core_and_rejects_short_storage() {
    let mut bytes = vec![MaybeUninit::uninit(); 4 * ROOT + 1];
    assert!(matches!(
        FixedPools::<3>::try_buddy(&mut bytes[..3 * ROOT - 1], HOME, RING),
        Err(PoolError::InsufficientStorage)
    ));
    let options = ConformanceOptions {
        seed: 0x8a11_0c01,
        steps: if cfg!(miri) { 12 } else { 256 },
        max_live_blocks: 8,
        max_request_size: 128,
        max_alignment: 256,
    };
    let mut runner = ConformanceRunner::new(Factory(Some(&mut bytes[1..])), options);
    let report = runner.run();
    assert_eq!(
        report.cases_run, report.cases_passed,
        "{:?}",
        report.failures
    );
    assert!(report.skipped_cases.is_empty());
}

#[test]
fn full_roots_probe_in_order_trim_and_reacquire_the_exact_same_windows() {
    let mut bytes = vec![MaybeUninit::uninit(); 4 * ROOT];
    let mut pool = FixedPools::<3>::try_buddy(&mut bytes, FixedHome::new(2), RING).expect("pool");
    let req = req(ROOT, ROOT);
    let blocks = [2, 0, 1].map(|id| {
        let ptr = pool.try_allocate(req).expect("independent root");
        assert_eq!(ptr.addr().get(), pool.window(id).expect("interval").start());
        assert_eq!(ptr.addr().get() % ROOT, 0);
        ptr
    });
    let err = pool.try_allocate(req).expect_err("all busy");
    assert_eq!(err.failure_count(), 3);
    assert_eq!(pool.try_trim_shard(0, 17), Some(Ok(TrimReport::default())));
    // SAFETY: Exactly the allocation in the first physical root.
    unsafe { pool.lane(2).expect("lane").release(blocks[1], req) };
    assert_eq!(pool.try_trim_shard(0, 0), Some(Ok(TrimReport::default())));
    assert_eq!(
        pool.try_trim_shard(0, 1),
        Some(Ok(TrimReport::new(ROOT, 1)))
    );
    let replacement = pool.try_allocate(req).expect("reacquired");
    assert_eq!(replacement, blocks[1]);
    // SAFETY: Use the fresh pointer, never the old alias at the same address.
    unsafe {
        pool.release(replacement, req);
        pool.release(blocks[0], req);
        pool.release(blocks[2], req);
    }
}

#[test]
fn slab_returns_pages_only_to_its_own_buddy_and_reports_local_statistics() {
    let mut bytes = vec![MaybeUninit::uninit(); 4 * ROOT];
    let invalid = SlabOptions {
        slab_size: ROOT * 2,
        ..SLAB
    };
    assert!(matches!(
        FixedPools::<3>::try_slab(&mut bytes, invalid, HOME, RING),
        Err(PoolError::Engine { index: 0, .. })
    ));
    let mut pool = FixedPools::<3>::try_slab(&mut bytes, SLAB, HOME, RING).expect("pool");
    assert_eq!(
        pool.try_allocate(req(49, 16)),
        Err(AllocError::unsupported_layout())
    );
    let request = req(33, 16);
    let anchor = Domain::new(&pool);
    let handle = anchor.handle();
    assert!(prove_same_domain(&handle, &anchor.handle()).is_some());
    assert!(prove_same_domain(&handle, &Domain::new(&pool).handle()).is_none());
    let first = handle.try_allocate(request).expect("first");
    let second = pool
        .lane(1)
        .expect("second lane")
        .try_allocate(request)
        .expect("second");
    let mut nodes = [None; 24];
    let mut counters = [None; 64];
    let mut out = InspectOutput::new(&mut nodes, &mut counters).expect("empty");
    let report = out.capture(&pool);
    assert!(!report.nodes_truncated());
    let ids: Vec<_> = out
        .nodes()
        .iter()
        .flatten()
        .filter(|node| node.component() == "allocx-shard::Shard")
        .map(|node| node.instance_index())
        .collect();
    assert_eq!(ids, [Some(0), Some(1), Some(2)]);
    // SAFETY: A handle borrowing the complete root preserves its domain.
    unsafe { handle.release(second, request) };
    assert_eq!(
        pool.try_trim_shard(1, 1),
        Some(Ok(TrimReport::new(SLAB.slab_size, 1)))
    );
    assert_eq!(pool.try_trim_shard(0, 1), Some(Ok(TrimReport::default())));
    // SAFETY: Trimming other pages leaves this live allocation valid.
    unsafe { pool.release(first, request) };
    assert_eq!(
        pool.try_trim_shard(0, 1),
        Some(Ok(TrimReport::new(SLAB.slab_size, 1)))
    );
}

#[test]
#[cfg_attr(miri, ignore = "contended parking mutex uses native OS waits")]
fn synchronized_workers_handoff_payloads_across_lanes_and_concentrate_releases() {
    let mut bytes = vec![MaybeUninit::uninit(); 4 * ROOT];
    let pool = FixedPools::<3>::try_slab(&mut bytes, SLAB, HOME, RING).expect("pool");
    let pool = &pool;
    let request = req(16, 8);
    for hot in [false, true] {
        thread::scope(|scope| {
            for worker in 0..3 {
                let home = if hot { 0 } else { worker };
                let producer = pool.lane(home).expect("source");
                let consumer = pool.lane((home + 1 + worker % 2) % 3).expect("sink");
                let (send, receive) = sync_channel::<AtomicPtr<u8>>(8);
                scope.spawn(move || {
                    for seq in 0..512_u64 {
                        let ptr = producer.try_allocate(request).expect("slot");
                        // SAFETY: The unique live allocation is 8-aligned, 16 bytes.
                        unsafe { ptr.cast::<[u64; 2]>().write([worker as u64, seq]) };
                        // A by-value one-way carrier, not an assertion that
                        // arbitrary raw pointers are safe to send or access.
                        send.send(AtomicPtr::new(ptr.as_ptr())).expect("transfer");
                    }
                });
                scope.spawn(move || {
                    for seq in 0..512_u64 {
                        let carrier = receive.recv().expect("owned transfer");
                        let ptr = NonNull::new(carrier.into_inner()).expect("non-null");
                        // SAFETY: Channel synchronization transfers unique
                        // ownership of these exact initialized bytes.
                        unsafe {
                            assert_eq!(ptr.cast::<[u64; 2]>().read(), [worker as u64, seq]);
                            consumer.release(ptr, request);
                        }
                    }
                });
            }
        });
    }
}
