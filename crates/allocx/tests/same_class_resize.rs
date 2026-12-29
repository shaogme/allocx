#![cfg(all(
    feature = "buddy",
    feature = "buffer",
    feature = "slab",
    feature = "vec"
))]

use core::{
    alloc::Layout,
    cell::Cell,
    mem::{MaybeUninit, align_of},
};

use allocx::{
    buddy::{Buddy, BuddyOptions, Geometry, Inline64K},
    buffer::BufferSource,
    core::{AllocError, AllocRequest, Allocate, Release, ReserveError, Trim, TrimReport},
    slab::{Inline, Slab, SlabOptions},
    vec::{ReservePolicy, Vec},
};
use allocx_testkit::{TraceEvent, TracingAllocator};

#[cfg(feature = "deque")]
use allocx::deque::VecDeque;
#[cfg(feature = "deque")]
use core::{array::from_fn, ptr::from_ref};

#[cfg(all(feature = "quota", feature = "stats"))]
use allocx::{
    core::{Endpoint, Inspect, InspectOutput},
    quota::{Book, BudgetLimits, Overlap, Quota, QuotaLimits},
    stats::Stats,
};

#[cfg(all(feature = "quota", feature = "stats", feature = "route"))]
use allocx::route::{ByLayout, LayoutBounds};

#[repr(align(65536))]
struct Storage([MaybeUninit<u8>; 65536]);

impl Storage {
    fn new() -> Self {
        Self([MaybeUninit::uninit(); 65536])
    }

    fn buddy(&mut self) -> Buddy<BufferSource<'_>, Inline64K> {
        let options = BuddyOptions {
            root_order: 16,
            min_order: 4,
        };
        let geometry = Geometry::try_new(options, 1).expect("one root");
        Buddy::try_new_in(BufferSource::new(&mut self.0), geometry, Inline64K::new())
            .expect("64 KiB")
    }
}

fn request(bytes: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(bytes, align_of::<u64>()).expect("layout"))
        .expect("nonzero")
}

fn one_slot() -> SlabOptions {
    SlabOptions {
        slot_size: 25,
        slot_align: 8,
        slab_size: 64,
    }
}

fn pressure(background: usize) {
    let mut memory = Storage::new();
    let mut buddy = memory.buddy();
    let block = request(4096);
    let mut owners = [const { None }; 15];
    for p in &mut owners[..background] {
        *p = Some(buddy.try_allocate(block.exact()).expect("background"));
    }
    let mut v = Vec::try_with_capacity_with_policy_in(128, &buddy, ReservePolicy::exact())
        .expect("last vector block");
    for n in 0..128_u64 {
        v.try_push([n; 3]).expect("initial capacity");
    }
    let old = v.as_ptr().addr();
    v.try_reserve_with(1, ReservePolicy::exact())
        .expect("3,096 B still fit in 4 KiB");
    assert_eq!((v.len(), v.usable_capacity()), (128, 129));
    assert_eq!(v.as_ptr().addr(), old);
    for n in 128..170_u64 {
        v.try_reserve_with(1, ReservePolicy::exact())
            .expect("same order");
        v.try_push([n; 3]).expect("reserved tail");
    }
    assert_eq!(v.as_ptr().addr(), old);
    assert_eq!(buddy.live_blocks(), background + 1);
    assert_eq!(buddy.root_count(), 1);
    assert_eq!(
        v.try_reserve_with(1, ReservePolicy::exact()),
        Err(ReserveError::Alloc(AllocError::exhausted()))
    );
    assert_eq!((v.len(), v.usable_capacity()), (170, 170));
    assert_eq!(v.as_ptr().addr(), old);
    assert!(v.iter().copied().eq((0..170_u64).map(|n| [n; 3])));
    drop(v);
    for p in owners.into_iter().flatten() {
        // SAFETY: These owners were neither resized nor borrowed by the vector.
        unsafe { buddy.release(p) };
    }
    assert_eq!(buddy.live_blocks(), 0);
    let full = request(65536);
    let root = buddy
        .try_allocate(full.exact())
        .expect("all blocks coalesced");
    // SAFETY: Sole exact owner of the recovered root.
    unsafe { buddy.release(root) };
    assert_eq!(buddy.try_trim(1), Ok(TrimReport::new(65536, 1)));
}

#[test]
fn full_buddy_grows_vec_in_its_last_block() {
    pressure(15);
}

#[test]
fn spare_block_is_not_needed_for_same_order_growth() {
    pressure(14);
}

fn filled<A: Release>(a: A) -> Vec<u8, A> {
    let mut v = Vec::try_with_capacity_with_policy_in(17, a, ReservePolicy::exact())
        .expect("initial vector");
    for i in 0..17 {
        v.try_push(i).expect("initial capacity");
    }
    v
}

fn slab_growth<const N: usize>() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let mut slab =
        Slab::try_indexed_in(&buddy, one_slot(), Inline::<N>::new()).expect("single-slot layout");
    assert_eq!(slab.slot_capacity_per_page(), 1);
    let mut v = filled(&slab);
    let addr = v.as_ptr().addr();
    let unsupported = Err(ReserveError::Alloc(AllocError::unsupported_layout()));
    assert_eq!(v.try_reserve(1), unsupported);
    assert_eq!((v.usable_capacity(), v.as_ptr().addr()), (17, addr));
    for size in [24, 25] {
        v.try_reserve_with(size - 17, ReservePolicy::exact())
            .expect("same slot");
        assert_eq!((v.len(), v.usable_capacity()), (17, size));
        assert_eq!(v.as_ptr().addr(), addr);
        assert_eq!((slab.page_count(), buddy.live_blocks()), (1, 1));
    }
    assert_eq!(v.try_reserve_with(9, ReservePolicy::exact()), unsupported);
    assert_eq!((v.usable_capacity(), v.as_ptr().addr()), (25, addr));
    for i in 17..25 {
        v.try_push(i).expect("granted tail");
    }
    assert!(v.iter().copied().eq(0..25));
    drop(v);
    assert_eq!(slab.try_trim(1), Ok(TrimReport::new(64, 1)));
    assert_eq!(buddy.live_blocks(), 0);
}

#[test]
fn full_slab_cannot_lend_stride_padding() {
    slab_growth::<1>();
}

#[test]
fn spare_page_is_not_acquired_for_same_slot_growth() {
    slab_growth::<2>();
}

#[cfg(feature = "deque")]
fn queue<const N: usize>(wrap: bool) {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let slab =
        Slab::try_indexed_in(&buddy, one_slot(), Inline::<N>::new()).expect("single-slot pages");
    let mut deque = VecDeque::try_with_capacity_in(8, &slab).expect("initial deque");
    for i in 0..8_u8 {
        deque.try_push_back(i).expect("fill deque");
    }
    for i in 0..3 {
        assert_eq!(deque.pop_front(), Some(i));
    }
    let end = if wrap { 11 } else { 8 };
    for i in 8..end {
        deque.try_push_back(i).expect("wrap");
    }
    let old: [_; 8] = from_fn(|i| deque.get(i).map(|v| from_ref(v).addr()));
    let result = deque.try_reserve(9 - deque.len());
    if N == 1 {
        assert_eq!(
            result,
            Err(ReserveError::Alloc(AllocError::metadata_exhausted()))
        );
        assert_eq!(deque.usable_capacity(), 8);
        for (i, p) in old.iter().enumerate() {
            assert_eq!(deque.get(i).map(|v| from_ref(v).addr()), *p);
        }
    } else {
        result.expect("spare page");
        assert_eq!(deque.usable_capacity(), 16);
        let base = from_ref(deque.get(0).expect("nonempty queue")).addr();
        assert_ne!(Some(base), old[0]);
        for (i, v) in deque.iter().enumerate() {
            assert_eq!(from_ref(v).addr(), base + i);
        }
    }
    assert!(deque.iter().copied().eq(3..end));
    drop(deque);
    drop(slab);
    assert_eq!(buddy.live_blocks(), 0);
}

#[cfg(feature = "deque")]
#[test]
fn both_wrapped_and_shifted_queues_require_a_real_move() {
    for wrap in [false, true] {
        queue::<1>(wrap);
        queue::<2>(wrap);
    }
}

#[cfg(all(feature = "quota", feature = "stats"))]
fn live(a: &impl Inspect) -> usize {
    let mut nodes = [None; 8];
    let mut counters = [None; 32];
    let mut out = InspectOutput::new(&mut nodes, &mut counters).expect("inspect buffers");
    out.capture(a);
    out.nodes()[0]
        .expect("root node")
        .stats()
        .live_requested_bytes()
        .expect("live requested bytes")
}

#[cfg(all(feature = "quota", feature = "stats"))]
#[test]
fn net_growth_is_admitted_before_reusing_a_slot() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let slab = Slab::try_indexed_in(&buddy, one_slot(), Inline::<1>::new()).expect("one slot");
    let quota = Quota::new(&slab, QuotaLimits::new(24, 1));
    let stats = Stats::new(&quota);
    let mut v = filled(&stats);
    let old = v.as_ptr().addr();
    assert_eq!(
        v.try_reserve_with(8, ReservePolicy::exact()),
        Err(ReserveError::Alloc(AllocError::quota_exceeded()))
    );
    assert_eq!((v.usable_capacity(), v.as_ptr().addr()), (17, old));
    assert_eq!((live(&quota), live(&stats)), (17, 17));
    v.try_reserve_with(7, ReservePolicy::exact())
        .expect("admitted growth");
    assert_eq!((v.usable_capacity(), v.as_ptr().addr()), (24, old));
    assert_eq!((live(&quota), live(&stats)), (24, 24));
    assert!(v.iter().copied().eq(0..17));
    drop(v);
    assert_eq!((live(&quota), live(&stats)), (0, 0));
}

#[cfg(all(feature = "quota", feature = "stats"))]
#[test]
fn overlap_still_reserves_both_blocks_before_replacement() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    for (peak, scratch) in [(40, 24), (41, 23), (41, 24)] {
        let limits = BudgetLimits::unlimited()
            .with_overlap(peak, 2)
            .with_transient(scratch);
        let book = Book::<1>::new(limits);
        let endpoint = Overlap::new(&buddy, book.bind::<Endpoint>().expect("endpoint port"));
        let mut v = filled(&endpoint);
        let addr = v.as_ptr().addr();
        let result = v.try_reserve_with(7, ReservePolicy::exact());
        if peak == 41 && scratch == 24 {
            result.expect("overlap and transient budget");
            assert_eq!(v.usable_capacity(), 24);
            assert_ne!(addr, v.as_ptr().addr());
            assert_eq!(book.snapshot().overlap().peak_charged, 41);
            assert_eq!(book.snapshot().transient().peak_charged, 24);
        } else {
            assert_eq!(
                result,
                Err(ReserveError::Alloc(AllocError::quota_exceeded()))
            );
            assert_eq!((v.usable_capacity(), v.as_ptr().addr()), (17, addr));
        }
        assert_eq!(book.snapshot().transient().held, 0);
        assert_eq!(book.snapshot().overlap().held, v.usable_capacity());
        assert!(v.iter().copied().eq(0..17));
        drop(v);
        assert_eq!(book.snapshot().overlap().held, 0);
    }
    assert_eq!(buddy.live_blocks(), 0);
}

#[cfg(all(feature = "quota", feature = "stats", feature = "route"))]
#[test]
fn layout_route_must_change_endpoints_even_within_one_order() {
    let mut a = Storage::new();
    let mut b = Storage::new();
    let left = Stats::new(a.buddy());
    let right = Stats::new(b.buddy());
    // SAFETY: Independent exclusive buffers are disjoint for their full lifetimes.
    let route = unsafe {
        ByLayout::new(
            &left,
            LayoutBounds::try_new(24, 8).expect("24-byte boundary"),
            &right,
        )
    };
    let mut v = filled(&route);
    let old = v.as_ptr().addr();
    v.try_reserve_with(7, ReservePolicy::exact())
        .expect("same route");
    assert_eq!(old, v.as_ptr().addr());
    assert_eq!((live(&left), live(&right)), (24, 0));
    v.try_reserve_with(8, ReservePolicy::exact())
        .expect("separate route");
    assert_ne!(old, v.as_ptr().addr());
    assert!(v.iter().copied().eq(0..17));
    assert_eq!((live(&left), live(&right)), (0, 25));
    drop(v);
    assert_eq!((live(&left), live(&right)), (0, 0));
}

#[test]
fn raw_buffer_records_full_requests_after_success_and_failure() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let trace = TracingAllocator::new(&buddy, 4).expect("trace buffer");
    let mut v = Vec::try_with_capacity_with_policy_in(3, &trace, ReservePolicy::exact())
        .expect("trace owner");
    v.try_push(43_u64).expect("first value");
    let addr = v.as_ptr().addr();
    v.try_reserve_with(3, ReservePolicy::exact())
        .expect("same-order resize");
    assert_eq!(v.as_ptr().addr(), addr);
    let reject = AllocError::unsupported_layout();
    assert_eq!(
        v.try_reserve_with(8192, ReservePolicy::exact()),
        Err(ReserveError::Alloc(reject))
    );
    assert_eq!(v.as_slice(), &[43]);
    drop(v);
    let snapshot = trace.try_snapshot().expect("trace");
    assert!(!snapshot.overflowed);
    assert_eq!(
        snapshot.events,
        [
            TraceEvent::Allocate {
                sequence: 0,
                granted: Some(24),
                request: request(24),
                result: Ok(())
            },
            TraceEvent::Resize {
                sequence: 1,
                old_granted: 24,
                granted: 32,
                old: request(24),
                new: request(32),
                range_count: 1,
                result: Ok(())
            },
            TraceEvent::Resize {
                sequence: 2,
                old_granted: 32,
                granted: 32,
                old: request(32),
                new: request(8193 * 8),
                range_count: 1,
                result: Err(reject)
            },
            TraceEvent::Release {
                sequence: 3,
                granted: Some(32),
                request: request(32)
            },
        ]
    );
}

#[repr(C)]
#[derive(Debug)]
struct Padded<'a> {
    tag: u8,
    drops: &'a Cell<usize>,
}

impl Drop for Padded<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

#[test]
fn empty_zero_sized_and_padded_values_keep_their_ownership() {
    let mut memory = Storage::new();
    let buddy = memory.buddy();
    let mut empty = Vec::<u8, _>::new_in(&buddy);
    empty
        .try_reserve_with(0, ReservePolicy::exact())
        .expect("zero reserve");
    let mut zst = Vec::new_in(&buddy);
    zst.try_push(()).expect("zero-sized value");
    zst.try_reserve_with(8, ReservePolicy::exact())
        .expect("zero-sized reserve");
    assert_eq!(buddy.live_blocks(), 0);
    let drops = Cell::new(0);
    let mut values = Vec::try_with_capacity_with_policy_in(3, &buddy, ReservePolicy::exact())
        .expect("three padded values");
    for tag in 0..3 {
        values
            .try_push(Padded { tag, drops: &drops })
            .expect("initial capacity");
    }
    let old = values.as_ptr().addr();
    values
        .try_reserve_with(1, ReservePolicy::exact())
        .expect("same-order tail");
    assert_eq!(values.as_ptr().addr(), old);
    assert!(values.iter().map(|v| v.tag).eq(0..3));
    assert_eq!(drops.get(), 0);
    drop(values);
    assert_eq!(drops.get(), 3);
    assert_eq!(buddy.live_blocks(), 0);
}
