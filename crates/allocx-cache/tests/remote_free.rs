#![cfg(feature = "remote-free")]
#![cfg(feature = "remote-free")]

use std::{
    alloc::{Layout, alloc, dealloc},
    array,
    sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};

use allocx_cache::{ThreadCache, ThreadCacheClass, ThreadCacheStorage};
use allocx_core::{AllocError, AllocRequest, Allocate, Release};
use core::ptr::NonNull;

struct TrackingAllocator {
    allocations: AtomicUsize,
    releases: AtomicUsize,
    fail_at: AtomicUsize,
}

struct SendBlock(NonNull<u8>);

// SAFETY: Each block is transferred to one producer and released exactly once.
unsafe impl Send for SendBlock {}

impl TrackingAllocator {
    const fn new() -> Self {
        Self {
            allocations: AtomicUsize::new(0),
            releases: AtomicUsize::new(0),
            fail_at: AtomicUsize::new(0),
        }
    }
}

impl SendBlock {
    fn release<const R: usize>(
        self,
        cache: &'static ThreadCache<TrackingAllocator, 1, 16, R>,
        request: AllocRequest,
    ) {
        // SAFETY: This wrapper exclusively owns the transferred block and preserves its request.
        unsafe { cache.release(self.0, request) };
    }
}

// SAFETY: The test allocator delegates each exact request to the host allocator and tracks no
// per-block metadata; successful blocks remain live until their matching release.
unsafe impl Allocate for TrackingAllocator {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let call = self.allocations.fetch_add(1, Ordering::Relaxed) + 1;
        if self.fail_at.load(Ordering::Relaxed) == call {
            return Err(AllocError::exhausted());
        }
        // SAFETY: `request` is a valid non-zero layout and successful blocks are released exactly once.
        NonNull::new(unsafe { alloc(*request.layout()) }).ok_or_else(AllocError::exhausted)
    }
}

// SAFETY: Each pointer is returned to the host allocator with the exact request that created it.
unsafe impl Release for TrackingAllocator {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        self.releases.fetch_add(1, Ordering::Relaxed);
        // SAFETY: The caller supplies the live pointer and exact request for this allocation domain.
        unsafe { dealloc(pointer.as_ptr(), *request.layout()) };
    }
}

fn request() -> AllocRequest {
    let layout = Layout::from_size_align(8, 8).unwrap_or_else(|_| panic!("valid test layout"));
    AllocRequest::try_new(layout).unwrap_or_else(|_| panic!("non-zero test request"))
}

fn class() -> ThreadCacheClass {
    let layout = Layout::from_size_align(16, 8).unwrap_or_else(|_| panic!("valid test layout"));
    ThreadCacheClass::try_new(layout).unwrap_or_else(|_| panic!("valid test class"))
}

#[test]
fn remote_release_is_drained_by_its_live_owner() {
    static UPSTREAM: TrackingAllocator = TrackingAllocator::new();
    static STORAGE: ThreadCacheStorage<TrackingAllocator, 1, 16, 1> = ThreadCacheStorage::new();
    let cache = STORAGE
        .try_init_in(&UPSTREAM, [class()])
        .unwrap_or_else(|_| panic!("static cache storage must initialize"));
    let request = request();
    let (block_tx, block_rx) = mpsc::sync_channel(0);
    let (resume_tx, resume_rx) = mpsc::sync_channel(0);
    let worker = thread::spawn(move || {
        let block = cache
            .try_allocate(request)
            .unwrap_or_else(|error| panic!("owner allocation failed: {error}"));
        assert!(block_tx.send(SendBlock(block)).is_ok());
        assert!(resume_rx.recv().is_ok());
        let reused = cache
            .try_allocate(request)
            .unwrap_or_else(|error| panic!("owner allocation after drain failed: {error}"));
        let address = reused.as_ptr() as usize;
        // SAFETY: The owner uniquely reacquired the remote-freed block.
        unsafe { cache.release(reused, request) };
        address
    });

    let block = block_rx
        .recv()
        .unwrap_or_else(|_| panic!("owner must publish its block"));
    let address = block.0.as_ptr() as usize;
    block.release(cache, request);
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 0);
    assert!(resume_tx.send(()).is_ok());
    let reused_address = worker
        .join()
        .unwrap_or_else(|_| panic!("owner thread must exit normally"));

    assert_eq!(reused_address, address);
    assert_eq!(UPSTREAM.allocations.load(Ordering::Relaxed), 3);
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 3);
}

#[test]
fn remote_queue_full_falls_back_to_the_same_upstream() {
    static UPSTREAM: TrackingAllocator = TrackingAllocator::new();
    static STORAGE: ThreadCacheStorage<TrackingAllocator, 1, 16, 1> = ThreadCacheStorage::new();
    let cache = STORAGE
        .try_init_in(&UPSTREAM, [class()])
        .unwrap_or_else(|_| panic!("static cache storage must initialize"));
    let request = request();
    let (block_tx, block_rx) = mpsc::sync_channel(0);
    let (resume_tx, resume_rx) = mpsc::sync_channel(0);
    let worker = thread::spawn(move || {
        let first = cache
            .try_allocate(request)
            .unwrap_or_else(|error| panic!("first owner allocation failed: {error}"));
        let second = cache
            .try_allocate(request)
            .unwrap_or_else(|error| panic!("second owner allocation failed: {error}"));
        assert!(block_tx.send(SendBlock(first)).is_ok());
        assert!(block_tx.send(SendBlock(second)).is_ok());
        assert!(resume_rx.recv().is_ok());
        let reused = cache
            .try_allocate(request)
            .unwrap_or_else(|error| panic!("owner allocation after drain failed: {error}"));
        let address = reused.as_ptr() as usize;
        // SAFETY: The owner uniquely reacquired the block retained by its remote queue.
        unsafe { cache.release(reused, request) };
        address
    });

    let first = block_rx
        .recv()
        .unwrap_or_else(|_| panic!("owner must publish first block"));
    let first_address = first.0.as_ptr() as usize;
    let second = block_rx
        .recv()
        .unwrap_or_else(|_| panic!("owner must publish second block"));
    first.release(cache, request);
    second.release(cache, request);
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 1);
    assert!(resume_tx.send(()).is_ok());
    let reused_address = worker
        .join()
        .unwrap_or_else(|_| panic!("owner thread must exit normally"));

    assert_eq!(reused_address, first_address);
    assert_eq!(UPSTREAM.allocations.load(Ordering::Relaxed), 4);
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 4);
}

#[test]
fn closed_owner_stays_alive_until_its_last_client_block_is_released() {
    static UPSTREAM: TrackingAllocator = TrackingAllocator::new();
    static STORAGE: ThreadCacheStorage<TrackingAllocator, 1, 16, 2> = ThreadCacheStorage::new();
    let cache = STORAGE
        .try_init_in(&UPSTREAM, [class()])
        .unwrap_or_else(|_| panic!("static cache storage must initialize"));
    let request = request();
    let worker_cache = cache;
    let block = thread::spawn(move || {
        let pointer = worker_cache
            .try_allocate(request)
            .unwrap_or_else(|error| panic!("worker allocation failed: {error}"));
        SendBlock(pointer)
    })
    .join()
    .unwrap_or_else(|_| panic!("owner thread must exit normally"));

    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 1);
    block.release(cache, request);
    assert_eq!(UPSTREAM.allocations.load(Ordering::Relaxed), 3);
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 3);
}

#[test]
fn owner_descriptor_allocation_failure_uses_owner_null_fallback() {
    static UPSTREAM: TrackingAllocator = TrackingAllocator::new();
    static STORAGE: ThreadCacheStorage<TrackingAllocator, 1, 16, 1> = ThreadCacheStorage::new();
    UPSTREAM.fail_at.store(2, Ordering::Relaxed);
    let cache = STORAGE
        .try_init_in(&UPSTREAM, [class()])
        .unwrap_or_else(|_| panic!("static cache storage must initialize"));
    let request = request();
    let block = cache
        .try_allocate(request)
        .unwrap_or_else(|error| panic!("owner-null fallback allocation failed: {error}"));

    // SAFETY: The owner-null allocation remains an exact upstream class block.
    unsafe { cache.release(block, request) };
    assert_eq!(UPSTREAM.allocations.load(Ordering::Relaxed), 3);
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 1);
    assert_eq!(cache.cached_blocks_current_thread(), 0);
}

#[test]
fn concurrent_producers_publish_distinct_blocks_for_the_single_owner() {
    static UPSTREAM: TrackingAllocator = TrackingAllocator::new();
    static STORAGE: ThreadCacheStorage<TrackingAllocator, 1, 16, 16> = ThreadCacheStorage::new();
    let cache = STORAGE
        .try_init_in(&UPSTREAM, [class()])
        .unwrap_or_else(|_| panic!("static cache storage must initialize"));
    let request = request();
    let (block_tx, block_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::sync_channel(0);
    let owner = thread::spawn(move || {
        let mut addresses = Vec::new();
        for _ in 0..16 {
            let block = cache
                .try_allocate(request)
                .unwrap_or_else(|error| panic!("owner allocation failed: {error}"));
            addresses.push(block.as_ptr() as usize);
            assert!(block_tx.send(SendBlock(block)).is_ok());
        }
        assert!(resume_rx.recv().is_ok());
        let mut reused = Vec::new();
        let mut allocations = Vec::new();
        for _ in 0..16 {
            let block = cache
                .try_allocate(request)
                .unwrap_or_else(|error| panic!("owner allocation after drain failed: {error}"));
            reused.push(block.as_ptr() as usize);
            allocations.push(block);
        }
        addresses.sort_unstable();
        reused.sort_unstable();
        assert_eq!(reused, addresses);
        for block in allocations {
            // SAFETY: Each allocation was uniquely reacquired from the owner's cache.
            unsafe { cache.release(block, request) };
        }
    });

    let mut blocks = Vec::new();
    for _ in 0..16 {
        blocks.push(
            block_rx
                .recv()
                .unwrap_or_else(|_| panic!("owner must publish every block")),
        );
    }
    let mut groups: [Vec<SendBlock>; 4] = array::from_fn(|_| Vec::new());
    let group_count = groups.len();
    for (index, block) in blocks.into_iter().enumerate() {
        if let Some(group) = groups.get_mut(index % group_count) {
            group.push(block);
        }
    }
    let producers: Vec<_> = groups
        .into_iter()
        .map(|group| {
            thread::spawn(move || {
                for block in group {
                    block.release(cache, request);
                }
            })
        })
        .collect();
    for producer in producers {
        assert!(producer.join().is_ok());
    }
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 0);
    assert!(resume_tx.send(()).is_ok());
    assert!(owner.join().is_ok());

    assert_eq!(UPSTREAM.allocations.load(Ordering::Relaxed), 18);
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 18);
}

#[test]
fn producer_release_racing_owner_close_is_drained_or_fallback_released() {
    static UPSTREAM: TrackingAllocator = TrackingAllocator::new();
    static STORAGE: ThreadCacheStorage<TrackingAllocator, 1, 16, 16> = ThreadCacheStorage::new();
    let cache = STORAGE
        .try_init_in(&UPSTREAM, [class()])
        .unwrap_or_else(|_| panic!("static cache storage must initialize"));
    let request = request();
    let (block_tx, block_rx) = mpsc::channel();
    let barrier = Arc::new(Barrier::new(5));
    let owner_barrier = Arc::clone(&barrier);
    let owner = thread::spawn(move || {
        for _ in 0..16 {
            let block = cache
                .try_allocate(request)
                .unwrap_or_else(|error| panic!("owner allocation failed: {error}"));
            assert!(block_tx.send(SendBlock(block)).is_ok());
        }
        owner_barrier.wait();
    });

    let mut blocks = Vec::new();
    for _ in 0..16 {
        blocks.push(
            block_rx
                .recv()
                .unwrap_or_else(|_| panic!("owner must publish every block")),
        );
    }
    let mut groups: [Vec<SendBlock>; 4] = array::from_fn(|_| Vec::new());
    let group_count = groups.len();
    for (index, block) in blocks.into_iter().enumerate() {
        if let Some(group) = groups.get_mut(index % group_count) {
            group.push(block);
        }
    }
    let producers: Vec<_> = groups
        .into_iter()
        .map(|group| {
            let producer_barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                producer_barrier.wait();
                for block in group {
                    block.release(cache, request);
                }
            })
        })
        .collect();
    for producer in producers {
        assert!(producer.join().is_ok());
    }
    assert!(owner.join().is_ok());

    assert_eq!(UPSTREAM.allocations.load(Ordering::Relaxed), 18);
    assert_eq!(UPSTREAM.releases.load(Ordering::Relaxed), 18);
}
