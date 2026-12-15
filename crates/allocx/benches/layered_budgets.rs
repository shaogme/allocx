//! Linux x86_64 reference paths. Keep correctness checks outside the paired
//! hot loops where possible. A time sample never contains a competing case.
use std::{
    alloc::{Layout, alloc, dealloc},
    hint::black_box,
    mem::{MaybeUninit, size_of},
    ptr::NonNull,
    time::{Duration, Instant},
};

use allocx::{
    buffer::BufferSource,
    cache::{CacheConfig, CachePolicy, OwnerRegistry, ThreadCacheClass, ThreadCacheStorage},
    core::{
        AllocError, AllocRequest, Allocate, BudgetPort, Endpoint, Lease, Metadata, Release,
        ResizeRange, Unmetered, Vm,
    },
    quota::{
        Book, BudgetLimits, Overlap, Port, Quota, QuotaLimits, ShardedQuota, Shared, SharedBook,
        Watermarks,
    },
    source::{BudgetedExtents, ExtentSource},
    vm::{PageState, VmSource},
};

const MIN: Duration = Duration::from_millis(50);
const LATENCY: usize = 512;
const Q: QuotaLimits = QuotaLimits::new(96, 1);
const LIMITS: BudgetLimits = BudgetLimits::unlimited()
    .with_overlap(160, 2)
    .with_transient(96);

#[derive(Clone, Copy)]
struct Heap;

struct Sample {
    ns: f64,
    p50: u128,
    p99: u128,
    iterations: usize,
}

// SAFETY: Pair host operations with their exact, nonzero layouts.
unsafe impl Allocate for Heap {
    fn try_allocate(&self, r: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        NonNull::new(unsafe { alloc(*r.layout()) }).ok_or_else(AllocError::exhausted)
    }
}

// SAFETY: Each benchmark gives the original uniquely owned block back.
unsafe impl Release for Heap {
    unsafe fn release(&self, p: NonNull<u8>, r: AllocRequest) {
        unsafe { dealloc(p.as_ptr(), *r.layout()) };
    }
}

fn sample(run: &mut impl FnMut(), count: &mut usize) -> Sample {
    let (n, elapsed) = loop {
        let start = Instant::now();
        for _ in 0..*count {
            run();
        }
        let elapsed = start.elapsed();
        if elapsed >= MIN {
            break (*count, elapsed);
        }
        let ratio = 55_000_000.0 / elapsed.as_nanos().max(1) as f64;
        *count = (*count as f64 * ratio.min(64.0)).ceil() as usize;
    };
    let mut latency = [0u128; LATENCY];
    for t in &mut latency {
        let start = Instant::now();
        run();
        *t = start.elapsed().as_nanos();
    }
    latency.sort_unstable();
    Sample {
        ns: elapsed.as_nanos() as f64 / n as f64,
        p50: latency[LATENCY / 2],
        p99: latency[LATENCY * 99 / 100],
        iterations: n,
    }
}

fn pairs(name: &str, mut control: impl FnMut(), mut candidate: impl FnMut()) {
    let mut a = 256;
    let mut b = 256;
    sample(&mut control, &mut a);
    sample(&mut candidate, &mut b);
    for i in 0..72 {
        let (left, right) = if i < 12 {
            (sample(&mut control, &mut a), sample(&mut control, &mut a))
        } else if i % 2 == 0 {
            (sample(&mut control, &mut a), sample(&mut candidate, &mut b))
        } else {
            let first = sample(&mut candidate, &mut b);
            (sample(&mut control, &mut a), first)
        };
        let order = if i < 12 {
            "AA"
        } else if i % 2 == 0 {
            "AB"
        } else {
            "BA"
        };
        println!(
            "{name} {order} {} {} {} {} {} {} {} {}",
            left.iterations,
            right.iterations,
            left.ns,
            right.ns,
            left.p50,
            right.p50,
            left.p99,
            right.p99
        );
    }
}

fn request(bytes: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(bytes, 8).expect("layout")).expect("size")
}

fn roundtrip(a: &impl Release, r: AllocRequest) {
    let p = a.try_allocate(black_box(r)).expect("allocate");
    // SAFETY: Return exactly this fresh, unused block.
    unsafe { a.release(black_box(p), r) };
}

fn moving(a: &impl Release, old: AllocRequest, new: AllocRequest) {
    let p = a.try_allocate(black_box(old)).expect("allocate");
    let ranges = [ResizeRange {
        source_offset: 0,
        destination_offset: 0,
        len: 64,
    }];
    // SAFETY: Preserve 64 initialized bytes, then retire the new owner.
    unsafe {
        p.write_bytes(13, 64);
        let result = a.try_resize(black_box(p), old, new, &ranges).expect("move");
        black_box(result.read());
        a.release(result, new);
    }
}

fn extent(s: &mut impl ExtentSource) {
    let block = s.try_acquire(black_box(request(1024))).expect("lease");
    // SAFETY: Exact whole extent, immediately after successful acquisition.
    unsafe { s.release_extent(black_box(block)) };
}

fn vm(port: &impl BudgetPort<Vm>) {
    let mut states = [PageState::ReservedFree];
    let mut source = VmSource::try_new_budgeted(1, &mut states, port).expect("map");
    extent(&mut source);
    black_box(source.try_decommit_free(usize::MAX).expect("decommit"));
    source.try_close().expect("release");
}

fn cache() {
    type M = Port<'static, Metadata, 1, Shared>;
    static BOOK: SharedBook<1> = SharedBook::new(BudgetLimits::unlimited());
    static S1: ThreadCacheStorage<Heap, 1, 2> = ThreadCacheStorage::new();
    static R1: OwnerRegistry<Heap, 1, 2, 1> = OwnerRegistry::new();
    static S2: ThreadCacheStorage<Heap, 1, 2, M> = ThreadCacheStorage::new();
    static R2: OwnerRegistry<Heap, 1, 2, 1, M> = OwnerRegistry::new();
    let class =
        ThreadCacheClass::try_new(Layout::from_size_align(64, 16).expect("layout")).expect("class");
    let a = S1
        .try_init_in(&Heap, [class], &R1, None, CachePolicy::default())
        .expect("A");
    let b = S2
        .try_init_budgeted(
            &Heap,
            &R2,
            CacheConfig {
                classes: [class],
                budget: None,
                policy: CachePolicy::default(),
            },
            BOOK.bind::<Metadata>().expect("slot"),
        )
        .expect("B");
    let r = request(37);
    pairs("prefix_cold", || roundtrip(a, r), || roundtrip(b, r));
    a.try_register_current_thread().expect("A TLS");
    b.try_register_current_thread().expect("B TLS");
    pairs("prefix_hot", || roundtrip(a, r), || roundtrip(b, r));
    a.retire_current_thread().expect("A drain");
    b.retire_current_thread().expect("B drain");
    assert_eq!(
        BOOK.snapshot().metadata.held,
        ThreadCacheStorage::<Heap, 1, 2, M>::metadata_bytes::<1>()
    );
}

fn main() {
    let book = Book::<1>::new(LIMITS);
    let shared = SharedBook::<1>::new(LIMITS);
    let a = Quota::new(Heap, Q);
    let b = Quota::new(
        Overlap::new(Heap, book.bind::<Endpoint>().expect("slot")),
        Q,
    );
    let c = Quota::new(
        Overlap::new(Heap, shared.bind::<Endpoint>().expect("slot")),
        Q,
    );
    let d = ShardedQuota::<_, 1>::try_new(Heap, Q, Watermarks::GLOBAL).expect("shard");
    let old = request(64);
    let new = request(96);
    eprintln!(
        "book1={} shared1={} port={} unmetered={}",
        size_of::<Book<1>>(),
        size_of::<SharedBook<1>>(),
        size_of::<Port<Endpoint, 1>>(),
        size_of::<Unmetered>()
    );
    pairs(
        "quota_overlap",
        || roundtrip(&a, old),
        || roundtrip(&b, old),
    );
    pairs("moving", || moving(&a, old, new), || moving(&b, old, new));
    pairs("shared", || moving(&b, old, new), || moving(&c, old, new));
    pairs("sharded", || roundtrip(&a, old), || roundtrip(&d, old));
    assert_eq!(book.snapshot().overlap.peak_held, 160);
    assert_eq!(shared.snapshot().transient.peak_charged, 96);
    let mut x = [MaybeUninit::uninit(); 4096];
    let mut y = [MaybeUninit::uninit(); 4096];
    let book = Book::<2>::new(BudgetLimits::unlimited());
    let mut raw = BufferSource::new(&mut x);
    let mut leased = BudgetedExtents::new(
        BufferSource::new(&mut y),
        book.bind::<Lease>().expect("slot"),
    );
    pairs("extent", || extent(&mut raw), || extent(&mut leased));
    let port = book.bind::<Vm>().expect("slot");
    pairs("vm", || vm(&Unmetered), || vm(&port));
    book.stop_admission();
    assert!(book.is_drained());
    cache();
}
