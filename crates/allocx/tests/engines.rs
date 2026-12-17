#![cfg(all(
    feature = "bootstrap",
    feature = "composition",
    feature = "slab-window"
))]

use core::{
    alloc::Layout,
    cell::Cell,
    mem::{MaybeUninit, forget},
};
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx::{
    arena::{Arena, ArenaResetError, Bump, ScopeOutcome, TailReclaim},
    buddy::{Buddy, BuddyOptions, Geometry, Inline},
    buffer::BufferSource,
    core::{
        AllocError, AllocRequest, Allocate, InspectOutput, Release, ResizeRange, Trim, TrimReport,
    },
    slab::{Inline as SlabInline, SlabOptions, WindowSlab},
    source::{Extent, ExtentSource, SourceError, SourceOutcome},
    vec::Vec as DomainVec,
};

#[cfg(all(feature = "vm", not(miri), target_os = "linux", target_arch = "x86_64"))]
use allocx::vm::{PageState, VmSource};

#[repr(align(256))]
struct Memory([MaybeUninit<u8>; 1024]);

struct Pool<'a> {
    data: [BufferSource<'a>; 4],
    start: usize,
    released: &'a Cell<usize>,
    fail_at: Option<usize>,
    calls: usize,
}

impl<'a> Pool<'a> {
    fn new(storage: &'a mut Memory, released: &'a Cell<usize>) -> Self {
        let start = storage.0.as_ptr().addr();
        let (parts, _) = storage.0.as_chunks_mut::<256>();
        let [a, b, c, d] = parts else {
            panic!("four adjacent leases")
        };
        Self {
            data: [
                BufferSource::new(a),
                BufferSource::new(b),
                BufferSource::new(c),
                BufferSource::new(d),
            ],
            start,
            released,
            fail_at: None,
            calls: 0,
        }
    }
}

// SAFETY: Each disjoint part belongs to exactly one BufferSource; the aligned
// storage is borrowed exclusively for the complete duration of the pool.
unsafe impl ExtentSource for Pool<'_> {
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError> {
        self.calls += 1;
        if self.fail_at == Some(self.calls) {
            return Err(SourceError::Exhausted);
        }
        for source in &mut self.data {
            if !source.is_leased() {
                return source.try_acquire(request);
            }
        }
        Err(SourceError::Exhausted)
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        let i = (extent.base().addr().get() - self.start) / 256;
        // SAFETY: The exact lease selects the unique issuing subdomain.
        unsafe { self.data[i].release_extent(extent) };
        self.released.set(self.released.get() + 1);
    }
}

fn request(bytes: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(bytes, 8).expect("valid layout"))
        .expect("nonzero")
}

fn options() -> BuddyOptions {
    BuddyOptions {
        root_order: 7,
        min_order: 4,
    }
}

#[test]
fn buddy_root_boundaries_failure_atomicity_and_complete_leases() {
    let mut storage = Memory([MaybeUninit::uninit(); 1024]);
    let released = Cell::new(0);
    let mut source = Pool::new(&mut storage, &released);
    source.fail_at = Some(2);
    let mut buddy = Buddy::try_new_in(
        source,
        Geometry::try_new(options(), 3).expect("geometry"),
        Inline::<3, 2, 4>::new(),
    )
    .expect("two bitmap bytes");
    let r = request(128);
    let first = buddy.try_allocate(r.exact()).expect("root");
    // SAFETY: The first block remains live across every growth attempt.
    unsafe { first.pointer().write(42) };
    assert_eq!(
        buddy
            .try_allocate(r.exact())
            .expect_err("operation must reject this request"),
        AllocError::exhausted()
    );
    assert_eq!(buddy.root_count(), 1);
    let second = buddy.try_allocate(r.exact()).expect("retry");
    let third = buddy.try_allocate(r.exact()).expect("third");
    assert_eq!(
        buddy
            .try_allocate(r.exact())
            .expect_err("operation must reject this request"),
        AllocError::exhausted()
    );
    assert_eq!(buddy.capacity(), 384);
    assert_eq!(buddy.try_trim(0), Ok(TrimReport::default()));
    let second_address = second.pointer();
    // SAFETY: The middle root is independent of both neighbors.
    unsafe { buddy.release(second) };
    assert_eq!(buddy.try_trim(1), Ok(TrimReport::new(256, 1)));
    let recycled = buddy.try_allocate(r.exact()).expect("reacquire");
    assert_eq!(recycled.pointer(), second_address);
    // SAFETY: All three root allocations are still live, disjoint and unique.
    unsafe {
        assert_eq!(first.pointer().read(), 42);
        buddy.release(first);
        buddy.release(recycled);
        buddy.release(third);
    }
    assert_eq!(buddy.try_trim(usize::MAX), Ok(TrimReport::new(768, 3)));
    assert_eq!(buddy.capacity(), 0);
    let again = buddy.try_allocate(r.exact()).expect("grow from zero");
    let SourceOutcome::Busy(buddy) = buddy.try_into_parts() else {
        panic!("live source escaped")
    };
    // SAFETY: The unique block follows its moved domain.
    unsafe { buddy.release(again) };
    assert!(matches!(buddy.try_into_parts(), SourceOutcome::Released(_)));
    assert_eq!(released.get(), 5);
}

#[test]
fn buddy_interleaved_orders_merge_within_one_root_only() {
    let mut storage = Memory([MaybeUninit::uninit(); 1024]);
    let released = Cell::new(0);
    let source = Pool::new(&mut storage, &released);
    let mut buddy = Buddy::try_new_in(
        source,
        Geometry::try_new(
            BuddyOptions {
                root_order: 8,
                min_order: 4,
            },
            4,
        )
        .expect("geometry"),
        Inline::<4, 4, 5>::new(),
    )
    .expect("pool");
    let r = request(16);
    let mut blocks = Vec::new();
    for _ in 0..64 {
        blocks.push(Some(
            buddy.try_allocate(r.exact()).expect("four full roots"),
        ));
    }
    for group in [0, 2, 1, 3] {
        for i in (group..64).step_by(4).rev() {
            #[cfg(feature = "engine-diagnostics")]
            let before = buddy.membership_checks();
            // SAFETY: The four residue classes partition all live blocks.
            unsafe { buddy.release(blocks[i].take().expect("live block")) };
            #[cfg(feature = "engine-diagnostics")]
            assert!(buddy.membership_checks() - before <= 4);
        }
    }
    assert_eq!(buddy.try_trim(usize::MAX), Ok(TrimReport::new(1024, 4)));
    assert_eq!(released.get(), 4);
}

#[test]
fn arena_trims_a_hole_and_preserves_both_neighbors() {
    let mut storage = Memory([MaybeUninit::uninit(); 1024]);
    let released = Cell::new(0);
    let mut source = Pool::new(&mut storage, &released);
    source.fail_at = Some(2);
    let mut arena = Arena::<_, Bump, 3>::try_chunked_in(source, 7, Bump)
        .ok()
        .expect("pool");
    let r = request(96);
    let a = arena.try_allocate(r.exact()).expect("first");
    assert_eq!(
        arena
            .try_allocate(r.exact())
            .expect_err("operation must reject this request"),
        AllocError::exhausted()
    );
    assert_eq!(arena.used(), 96);
    let b = arena.try_allocate(r.exact()).expect("middle");
    let c = arena.try_allocate(r.exact()).expect("last");
    assert_eq!(
        arena
            .try_allocate(request(129).exact())
            .expect_err("operation must reject this request"),
        AllocError::unsupported_layout()
    );
    // SAFETY: Live disjoint ranges; only b is returned before trim.
    unsafe {
        a.pointer().write(7);
        c.pointer().write(9);
        arena.release(b);
    }
    assert_eq!(arena.try_trim(1), Ok(TrimReport::new(256, 1)));
    assert_eq!((arena.capacity(), arena.used()), (256, 192));
    // SAFETY: Only the middle chunk was returned.
    unsafe {
        assert_eq!((a.pointer().read(), c.pointer().read()), (7, 9));
        arena.release(c);
        arena.release(a);
    }
    arena.try_reset().expect("empty");
    assert_eq!(arena.used(), 0);
    assert_eq!(arena.try_trim(usize::MAX), Ok(TrimReport::new(512, 2)));
    assert_eq!(arena.chunk_count(), 0);
    let d = arena.try_allocate(r.exact()).expect("regrow");
    // SAFETY: d is the only current block.
    unsafe { arena.release(d) };
    assert!(matches!(
        arena.try_into_source(),
        SourceOutcome::Released(_)
    ));
    assert_eq!(released.get(), 4);
}

struct Mark<'a>(&'a Cell<usize>);

impl Drop for Mark<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

#[test]
fn nested_scopes_rewind_spanning_chunks_and_run_only_typed_destructors() {
    let mut storage = Memory([MaybeUninit::uninit(); 1024]);
    let released = Cell::new(0);
    let drops = Cell::new(0);
    let mut arena =
        Arena::<_, Bump, 4>::try_chunked_in(Pool::new(&mut storage, &released), 7, Bump)
            .ok()
            .expect("pool");
    let r = request(96);
    let base = arena
        .try_allocate(request(16).exact())
        .expect("prior block");
    for _ in 0..6 {
        let result = arena.try_scope(|outer| {
            let a = outer.try_allocate(r.exact()).expect("outer");
            let child = outer.try_scope(|inner| {
                assert_eq!(
                    outer
                        .try_allocate(r.exact())
                        .expect_err("operation must reject this request"),
                    AllocError::would_block()
                );
                assert_eq!(outer.try_scope(|_| ()), Err(AllocError::would_block()));
                let b = inner.try_allocate(r.exact()).expect("child");
                let nested = inner.try_scope(|third| {
                    let extra = third
                        .try_allocate(request(40).exact())
                        .expect("third chunk");
                    // SAFETY: This child owns the new block even before values is created.
                    unsafe { third.release(extra) };
                    let mut values = DomainVec::new_in(third);
                    assert!(values.try_push(Mark(&drops)).is_ok());
                    37
                });
                assert_eq!(nested, Ok(ScopeOutcome::Rewound(37)));
                let old = b.pointer();
                // SAFETY: The first two frames can independently release their own blocks.
                unsafe {
                    outer.release(a);
                    inner.release(b);
                }
                old
            });
            let Ok(ScopeOutcome::Rewound(old)) = child else {
                panic!("child")
            };
            let next = outer.try_allocate(r.exact()).expect("reuse");
            assert_eq!(old, next.pointer());
            // SAFETY: Only the newly allocated block is released.
            unsafe { outer.release(next) };
        });
        assert_eq!(result, Ok(ScopeOutcome::Rewound(())));
        assert_eq!((arena.used(), arena.live_blocks()), (16, 1));
        assert_eq!(arena.chunk_count(), 3);
    }
    assert_eq!(drops.get(), 6);
    // SAFETY: This block predates all scopes and remains accessible.
    unsafe {
        base.pointer().write(5);
        assert_eq!(base.pointer().read(), 5);
        arena.release(base);
    }
    assert_eq!(arena.try_trim(usize::MAX), Ok(TrimReport::new(768, 3)));
}

#[test]
fn child_leak_cannot_be_cancelled_by_releasing_a_parent_block() {
    let mut storage = Memory([MaybeUninit::uninit(); 1024]);
    let mut arena = Arena::try_new_in(BufferSource::new(&mut storage.0), request(512), Bump)
        .ok()
        .expect("arena");
    let result = arena.try_scope(|outer| {
        let a = outer
            .try_allocate(request(32).exact())
            .expect("parent owner");
        let child = outer.try_scope(|inner| {
            // SAFETY: The suspended parent still owns a.
            unsafe { outer.release(a) };
            let mut abandoned = DomainVec::new_in(inner);
            assert!(abandoned.try_push(8u64).is_ok());
            forget(abandoned);
            23
        });
        assert_eq!(child, Ok(ScopeOutcome::OutstandingAllocations(23)));
        5
    });
    assert_eq!(result, Ok(ScopeOutcome::OutstandingAllocations(5)));
    assert_eq!(arena.blocked_scopes(), 2);
    assert_eq!(arena.live_blocks(), 1);
    assert!(arena.used() > 32);
    assert_eq!(
        arena.try_reset(),
        Err(ArenaResetError::OutstandingAllocations)
    );
    assert_eq!(arena.try_trim(usize::MAX), Ok(TrimReport::default()));
}

#[test]
fn panic_unwinds_frames_without_replaying_or_losing_the_parent() {
    let mut storage = Memory([MaybeUninit::uninit(); 1024]);
    let drops = Cell::new(0);
    let mut arena = Arena::try_new_in(BufferSource::new(&mut storage.0), request(512), Bump)
        .ok()
        .expect("arena");
    let result = arena.try_scope(|parent| {
        let panic = catch_unwind(AssertUnwindSafe(|| {
            let _ = parent.try_scope(|child| {
                let mut data = DomainVec::new_in(child);
                assert!(data.try_push(Mark(&drops)).is_ok());
                panic!("user callback");
            });
        }));
        assert!(panic.is_err());
        let p = parent.try_allocate(request(32).exact()).expect("resumed");
        // SAFETY: p was allocated by this outer frame after the child unwound.
        unsafe { parent.release(p) };
    });
    assert_eq!(result, Ok(ScopeOutcome::Rewound(())));
    assert_eq!(arena.used(), 0);
    assert_eq!(drops.get(), 1);
    let panic = catch_unwind(AssertUnwindSafe(|| {
        let _ = arena.try_scope(|child| {
            let _forgotten = child.try_allocate(request(8).exact()).expect("raw");
            panic!("unpaired");
        });
    }));
    assert!(panic.is_err());
    assert_eq!(arena.blocked_scopes(), 1);
    assert_eq!(arena.used(), 8);
}

fn slab_options() -> SlabOptions {
    SlabOptions {
        slot_size: 1,
        slot_align: 1,
        slab_size: 128,
    }
}

#[test]
fn window_masks_only_numeric_keys_and_returns_the_original_long_lease() {
    let mut storage = Memory([MaybeUninit::uninit(); 1024]);
    let released = Cell::new(0);
    let source = Pool::new(&mut storage, &released);
    let start = source.start;
    let mut slab = WindowSlab::try_in_window(source, start, slab_options(), SlabInline::<7>::new())
        .expect("sparse window");
    let r = AllocRequest::try_new(Layout::new::<u8>()).expect("byte");
    let count = slab.slot_capacity_per_page();
    assert!(count > usize::BITS as usize && !count.is_multiple_of(usize::BITS as usize));
    let mut slots = Vec::new();
    for _ in 0..4 * count {
        slots.push(slab.try_allocate(r.exact()).expect("slot"));
    }
    assert_eq!(slab.page_count(), 4);
    #[cfg(feature = "engine-diagnostics")]
    let before = slab.work().0;
    let address = slots[count].pointer();
    for p in slots.drain(count..2 * count) {
        // SAFETY: Each slot on the second page is returned once.
        unsafe { slab.release(p) };
    }
    #[cfg(feature = "engine-diagnostics")]
    assert_eq!(slab.work().0 - before, count);
    assert_eq!(slab.try_trim(1), Ok(TrimReport::new(256, 1)));
    let again = slab.try_allocate(r.exact()).expect("recycled page");
    assert_eq!(again.pointer(), address);
    // SAFETY: The first new slot is the only owner on the reacquired page.
    unsafe { slab.release(again) };
    for p in slots {
        // SAFETY: These slots are still live on the other three pages.
        unsafe {
            p.pointer().write(13);
            slab.release(p);
        }
    }
    assert_eq!(slab.try_trim(usize::MAX), Ok(TrimReport::new(1024, 4)));
    assert_eq!(released.get(), 5);
}

#[test]
fn window_rejects_a_valid_lease_outside_its_budget_without_leaking() {
    let mut storage = Memory([MaybeUninit::uninit(); 1024]);
    let released = Cell::new(0);
    let source = Pool::new(&mut storage, &released);
    let start = source.start;
    let slab =
        WindowSlab::try_in_window(source, start + 256, slab_options(), SlabInline::<2>::new())
            .expect("valid narrower window");
    assert_eq!(
        slab.try_allocate(
            AllocRequest::try_new(Layout::new::<u8>())
                .expect("byte")
                .exact()
        )
        .expect_err("operation must reject this request"),
        AllocError::unsupported_layout()
    );
    assert_eq!(slab.page_count(), 0);
    assert_eq!(released.get(), 1);
}

#[cfg(all(feature = "vm", not(miri), target_os = "linux", target_arch = "x86_64"))]
#[test]
fn vm_reclaims_only_after_whole_lease_return_and_closes_explicitly() {
    let mut records = [PageState::ReservedFree; 64];
    let source = VmSource::try_new(64 * 4096, &mut records).expect("vm");
    let order = source.page_size().trailing_zeros();
    let mut buddy = Buddy::try_new_in(
        source,
        Geometry::try_new(
            BuddyOptions {
                root_order: order,
                min_order: 4,
            },
            3,
        )
        .expect("geometry"),
        Inline::<3, 1024, 13>::new(),
    )
    .expect("vm roots");
    let r = request(1 << order);
    let a = buddy.try_allocate(r.exact()).expect("first");
    let b = buddy.try_allocate(r.exact()).expect("second");
    // SAFETY: b belongs to the second root and is uniquely returned.
    unsafe { buddy.release(b) };
    assert_eq!(
        buddy
            .try_reclaim_free(usize::MAX)
            .expect("still leased")
            .bytes_decommitted(),
        0
    );
    assert_eq!(buddy.try_trim(1), Ok(TrimReport::new(1 << order, 1)));
    let report = buddy.try_reclaim_free(usize::MAX).expect("decommit");
    assert_eq!(report.bytes_decommitted(), 1 << order);
    assert_eq!(report.committed_bytes_remaining(), Some(1 << order));
    // SAFETY: Decommit cannot touch a leased page.
    unsafe {
        a.pointer().write(29);
        assert_eq!(a.pointer().read(), 29);
        buddy.release(a);
    }
    let SourceOutcome::Released((source, _)) = buddy.try_into_parts() else {
        panic!("return")
    };
    let mut arena = Arena::<_, Bump, 2>::try_chunked_in(source, order, Bump)
        .ok()
        .expect("arena");
    assert_eq!(arena.try_trim(1), Ok(TrimReport::new(1 << order, 1)));
    assert_eq!(
        arena
            .try_reclaim_free(usize::MAX)
            .expect("decommit")
            .bytes_decommitted(),
        1 << order
    );
    let SourceOutcome::Released(mut source) = arena.try_into_source() else {
        panic!("return")
    };
    source.try_close().expect("no leases");
}

#[test]
fn tail_growth_after_a_middle_trim_uses_managed_bytes_not_the_long_lease() {
    let mut storage = Memory([MaybeUninit::uninit(); 1024]);
    let released = Cell::new(0);
    let mut arena =
        Arena::<_, _, 2>::try_chunked_in(Pool::new(&mut storage, &released), 7, TailReclaim)
            .ok()
            .expect("pool");
    let a = arena.try_allocate(request(96).exact()).expect("first");
    let mut b = arena.try_allocate(request(40).exact()).expect("second");
    // SAFETY: Distinct live allocations. The second is retained across trim.
    unsafe {
        b.pointer().write(42);
        arena.release(a)
    };
    assert_eq!((arena.used(), arena.capacity()), (136, 256));
    let mut nodes = [None; 1];
    let mut counters = [];
    let mut output = InspectOutput::new(&mut nodes, &mut counters).expect("inspect");
    output.capture(&arena);
    assert_eq!(
        output.nodes()[0].expect("arena").stats().retained_bytes(),
        Some(512)
    );
    assert_eq!(arena.try_trim(1), Ok(TrimReport::new(256, 1)));
    assert_eq!((arena.used(), arena.capacity()), (40, 128));
    let ranges = [ResizeRange {
        source_offset: 0,
        destination_offset: 0,
        len: 1,
    }];
    // SAFETY: Transfer only the initialized byte using exact current requests.
    unsafe {
        assert_eq!(
            arena.try_resize(&mut b, request(129).exact(), &ranges),
            Err(AllocError::unsupported_layout())
        );
        let previous = b.pointer();
        arena
            .try_resize(&mut b, request(128).exact(), &ranges)
            .expect("whole managed chunk");
        assert_eq!(previous, b.pointer());
        assert_eq!(b.pointer().read(), 42);
        arena.release(b);
    }
    assert_eq!(arena.used(), 0);
    assert_eq!(arena.try_trim(1), Ok(TrimReport::new(256, 1)));
    assert_eq!(released.get(), 2);
    let result = arena.try_scope(|frame| {
        let prefix = frame.try_allocate(request(80).exact()).expect("first");
        let mut v = DomainVec::new_in(frame);
        for i in 0..32_u32 {
            v.try_push(i).expect("cross chunk");
        }
        assert!(v.iter().copied().eq(0..32));
        assert_eq!(v.try_push(32).expect_err("too large").into_value(), 32);
        // SAFETY: The vector never overwrote this separate prefix.
        unsafe { frame.release(prefix) };
    });
    assert_eq!(result, Ok(ScopeOutcome::Rewound(())));
    assert_eq!((arena.used(), arena.chunk_count()), (0, 2));
    assert_eq!(arena.try_trim(usize::MAX), Ok(TrimReport::new(512, 2)));
    assert_eq!(released.get(), 4);
}
