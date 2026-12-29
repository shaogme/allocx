use core::{
    alloc::Layout,
    cell::{Cell, RefCell},
    mem::{MaybeUninit, align_of, size_of},
    ptr::{NonNull, eq},
};
use std::{
    process::abort,
    rc::{Rc, Weak},
};

use allocx_buddy::{
    Allocated, Borrowed, Buddy, BuddyOptions, BudgetedDirectory, Geometry, Index16, Index32,
    InitStage, Inline, Inline4K, Native, StorageKind,
};
use allocx_buffer::BufferSource;
use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, BackendDomain, Lease, LiveBlock, LiveSlot,
    Metadata, Release, ResizeRange, Trim, TrimReport,
};
use allocx_index::{Directory, Fork};
use allocx_quota::{Book, BudgetLimits};
use allocx_source::{BudgetedExtents, Extent, ExtentSource, SourceError, SourceOutcome};

#[repr(align(4096))]
struct Page([MaybeUninit<u8>; 4096]);

impl Page {
    fn new() -> Self {
        Self([MaybeUninit::uninit(); 4096])
    }

    fn source(&mut self) -> BufferSource<'_> {
        BufferSource::new(&mut self.0)
    }
}

fn geometry(root_order: u32, min_order: u32, roots: usize) -> Geometry {
    Geometry::try_new(
        BuddyOptions {
            root_order,
            min_order,
        },
        roots,
    )
    .expect("valid geometry")
}

fn request(size: usize, align: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(size, align).expect("valid layout"))
        .expect("nonzero")
}

#[test]
fn layouts_are_checked_before_binding_and_track_actual_target_width() {
    for (depth, bytes) in [
        (0, 1),
        (1, 1),
        (2, 1),
        (3, 2),
        (8, 64),
        (12, 1024),
        (16, 16384),
    ] {
        let g = geometry(4 + depth, 4, 1);
        let plan = g.metadata_plan::<Native>().expect("native");
        assert_eq!(plan.bitmap_bytes, bytes);
        assert_eq!(plan.orders, depth as usize + 1);
        assert_eq!(plan.link_bytes, size_of::<usize>());
    }
    let g = geometry(12, 4, 1);
    let p = g.metadata_plan::<Native>().expect("native");
    let o = p.offsets;
    let word = size_of::<usize>();
    assert_eq!(o.live, size_of::<Option<Extent>>());
    assert_eq!(o.keys, o.live + word);
    assert_eq!(o.branches, o.keys + word);
    assert_eq!(o.leaves_free, o.branches + size_of::<Fork>());
    assert_eq!(o.branches_free, o.leaves_free + 4);
    assert_eq!(o.heads, o.branches_free + 4);
    assert_eq!(o.maps, o.heads + 9 * word);
    assert_eq!(p.layout.size(), o.maps + 64);
    assert_eq!(p.layout.align(), align_of::<usize>());
    assert_eq!(size_of::<Directory>(), 8);
    let mut data = Page::new();
    let buddy = Buddy::try_new_in(data.source(), g, Inline4K::new()).expect("exact");
    let u = buddy.metadata_usage();
    assert_eq!(
        u.handle_bytes,
        size_of::<Buddy<BufferSource<'_>, Inline4K>>()
    );
    assert_eq!(u.kind, StorageKind::Inline);
    assert_eq!(
        u.control_bytes,
        (3 + 3 * usize::from(cfg!(feature = "diagnostics"))
            + 4 * usize::from(cfg!(feature = "diagnostic-events")))
            * word
            + 8
    );
    assert_eq!(u.reserved_bytes, p.layout.size());
    assert_eq!(u.external_bytes, 0);
    let native_min = (2 * word).trailing_zeros();
    assert!(
        geometry(native_min, native_min, 1)
            .metadata_plan::<Native>()
            .is_ok()
    );
    assert!(
        geometry(native_min, native_min - 1, 1)
            .metadata_plan::<Native>()
            .is_err()
    );
    assert!(
        geometry(usize::BITS - 2, 4, 1)
            .metadata_plan::<Native>()
            .is_ok()
    );
    for (h, n) in [
        (4, 0),
        (4, Directory::limit() + 1),
        (usize::BITS, 1),
        (usize::BITS - 1, 1),
        (usize::BITS - 2, 4),
        (3, 1),
    ] {
        let result = Geometry::try_new(
            BuddyOptions {
                root_order: h,
                min_order: 4,
            },
            n,
        );
        assert_eq!(
            result.expect_err("invalid geometry"),
            AllocError::unsupported_layout()
        );
    }
    #[cfg(target_pointer_width = "32")]
    assert!(geometry(3, 3, 1 << 28).metadata_plan::<Index32>().is_err());
}

#[test]
fn compact_codes_reserve_the_null_sentinel_over_the_entire_budget() {
    assert!(geometry(4, 4, 65535).metadata_plan::<Index16>().is_ok());
    assert!(geometry(4, 4, 65536).metadata_plan::<Index16>().is_err());
    assert!(geometry(16, 4, 15).metadata_plan::<Index16>().is_ok());
    assert!(geometry(16, 4, 16).metadata_plan::<Index16>().is_err());
    assert!(geometry(16, 2, 3).metadata_plan::<Index16>().is_ok());
    assert!(geometry(16, 2, 4).metadata_plan::<Index16>().is_err());
    assert!(geometry(16, 2, 1).metadata_plan::<Index32>().is_err());
    assert!(geometry(16, 3, 8).metadata_plan::<Index32>().is_ok());
    #[cfg(target_pointer_width = "64")]
    {
        assert!(
            geometry(5, 3, (1 << 30) - 1)
                .metadata_plan::<Index32>()
                .is_ok()
        );
        assert!(geometry(5, 3, 1 << 30).metadata_plan::<Index32>().is_err());
    }
}

#[test]
fn exact_buffer_move_trim_to_zero_regrowth_and_recovery() {
    let mut data = Page::new();
    let mut table = Page::new();
    let g = geometry(8, 2, 1);
    let p = g.metadata_plan::<Index16>().expect("small nodes");
    let n = p.layout.size();
    let start = table.0.as_mut_ptr();
    let buf = Borrowed::<Index16>::new(&mut table.0[..n]);
    let b = Buddy::try_new_in(data.source(), g, buf).expect("exact bytes");
    let usage = b.metadata_usage();
    assert_eq!(usage.kind, StorageKind::Borrowed);
    assert_eq!(usage.external_bytes, n);
    assert_eq!(usage.retained_bytes, 4096);
    assert_eq!(b.capacity(), 256);
    let r = request(4, 4);
    let blocks = [(); 64].map(|_| {
        let pointer = b.try_allocate(r.exact()).expect("one leaf each");
        // SAFETY: Exact request size and alignment match u32.
        unsafe { pointer.pointer().cast::<u32>().write(123) };
        pointer
    });
    let first = blocks[0].pointer();
    assert_eq!(
        b.try_allocate(r.exact()).err(),
        Some(AllocError::exhausted())
    );
    let SourceOutcome::Busy(mut moved) = b.try_into_parts() else {
        panic!("must retain live domain")
    };
    for p in blocks {
        // SAFETY: All owners are live across the engine move and unaliased.
        unsafe {
            assert_eq!(p.pointer().cast::<u32>().read(), 123);
            moved.release(p);
        }
    }
    assert_eq!(moved.try_trim(0), Ok(TrimReport::default()));
    assert_eq!(moved.try_trim(1), Ok(TrimReport::new(4096, 1)));
    assert_eq!(moved.metadata_usage().active_roots, 0);
    assert_eq!(moved.metadata_usage().external_bytes, n);
    let p = moved.try_allocate(r.exact()).expect("regrow");
    assert_eq!(p.pointer(), first);
    // SAFETY: The newly acquired owner has the original small request.
    unsafe { moved.release(p) };
    let SourceOutcome::Released((source, input)) = moved.try_into_parts() else {
        panic!("released")
    };
    assert!(!source.is_leased());
    let slice = input.into_buffer();
    assert_eq!(slice.len(), n);
    assert_eq!(slice.as_mut_ptr(), start);
}

#[test]
fn deep_split_stays_inside_its_half_and_coalesces_at_the_live_peer() {
    let mut data = Page::new();
    let mut table = Page::new();
    let buddy = Buddy::try_new_in(
        data.source(),
        geometry(12, 4, 1),
        Borrowed::<Index16>::new(&mut table.0),
    )
    .expect("valid compact tree");
    let small = request(24, 8);
    let half = request(2048, 8).exact();
    let low = buddy
        .try_allocate(small.with_ceiling(32).expect("bounded goal"))
        .expect("split to a low leaf");
    let start = low.pointer().addr().get();
    assert_eq!(low.granted_len(), 32);
    let high = buddy.try_allocate(half).expect("unaffected high half");
    assert_eq!(high.pointer().addr().get(), start + 2048);
    let peer = buddy.try_allocate(small.exact()).expect("adjacent leaf");
    assert_eq!(peer.pointer().addr().get(), start + 32);

    // SAFETY: The two canaries are inside the unique live ranges. After
    // releasing the low leaf, its live peer must stop the merge at that level.
    unsafe {
        peer.pointer().write(71);
        high.pointer().add(2047).write(99);
        buddy.release(low);
    }
    let low = buddy
        .try_allocate(small.exact())
        .expect("same order, no split");
    assert_eq!(low.pointer().addr().get(), start);
    // SAFETY: The neighbouring owners were not retired or modified.
    unsafe {
        assert_eq!(peer.pointer().read(), 71);
        buddy.release(peer);
        buddy.release(low);
    }
    let low = buddy
        .try_allocate(half)
        .expect("coalesced only the low half");
    assert_eq!(low.pointer().addr().get(), start);
    // SAFETY: Both independent half-root owners still have their exact requests.
    unsafe {
        assert_eq!(high.pointer().add(2047).read(), 99);
        buddy.release(high);
        buddy.release(low);
    }
    let root = buddy
        .try_allocate(request(4096, 8).exact())
        .expect("fully coalesced root");
    assert_eq!(root.pointer().addr().get(), start);
    // SAFETY: This is the only remaining live owner of this domain.
    unsafe { buddy.release(root) };
}

#[test]
fn live_slot_keeps_its_buddy_after_refusal_and_reissue() {
    let mut data = Page::new();
    let buddy =
        Buddy::try_new_in(data.source(), geometry(12, 4, 1), Inline4K::new()).expect("single root");
    let endpoint: &dyn Release = &buddy;
    let old = request(17, 8);
    let new = request(24, 8);
    let bad = request(4097, 8).exact();
    let mut slot = LiveSlot::new();
    assert_eq!(
        slot.try_allocate_with(endpoint, bad),
        Err(AllocError::unsupported_layout())
    );
    assert!(slot.is_empty());

    slot.try_allocate_with(endpoint, old.with_ceiling(31).expect("valid goal"))
        .expect("bounded live slot");
    let pointer = slot.pointer().expect("published");
    assert_eq!(slot.as_record().expect("record").granted_len(), 31);
    assert_eq!(
        slot.try_allocate_with(endpoint, bad),
        Err(AllocError::corrupt_state())
    );
    let neighbor = buddy.try_allocate(new.exact()).expect("next buddy");
    assert_eq!(neighbor.pointer().addr().get(), pointer.addr().get() + 32);
    let retained = [ResizeRange {
        source_offset: 22,
        destination_offset: 22,
        len: 1,
    }];
    // SAFETY: The initialized bytes lie in distinct live buddies. Resizing
    // the slot preserves byte 22, which starts beyond its original minimum.
    unsafe {
        pointer.add(22).write(5);
        neighbor.pointer().write(8);
        let block = slot.as_record_mut().expect("live record");
        assert_eq!(
            endpoint.try_resize(block, bad, &retained),
            Err(AllocError::unsupported_layout())
        );
        endpoint
            .try_resize(block, new.exact(), &retained)
            .expect("same order");
        assert_eq!(block.request(), new);
        assert_eq!(block.granted_len(), 24);
        assert_eq!(block.pointer(), pointer);
        assert_eq!(block.pointer().add(22).read(), 5);
        endpoint.release_from(&mut slot);
        assert_eq!(neighbor.pointer().read(), 8);
        buddy.release(neighbor);
    }
    assert!(slot.is_empty());
    assert_eq!(buddy.live_blocks(), 0);
    slot.try_allocate_with(endpoint, request(4096, 8).exact())
        .expect("coalesced root in the same slot");
    assert_eq!(slot.pointer(), Some(pointer));
    // SAFETY: The slot owns the new whole root and nothing borrows it.
    unsafe { endpoint.release_from(&mut slot) };
}

#[test]
fn rejects_short_or_misaligned_storage_and_preserves_both_inputs() {
    let mut data = Page::new();
    let mut table = Page::new();
    let g = geometry(12, 4, 1);
    let n = g.metadata_plan::<Native>().expect("layout").layout.size();
    for (offset, len) in [(0, n - 1), (1, n)] {
        let bytes = &mut table.0[offset..offset + len];
        let start = bytes.as_mut_ptr();
        let result = Buddy::try_new_in(data.source(), g, Borrowed::<Native>::new(bytes));
        let err = result.err().expect("bad buffer");
        let budget = err.budget().expect("size or alignment");
        if offset == 0 {
            assert_eq!(err.stage(), InitStage::Buffer);
            assert_eq!(err.alloc_error(), AllocError::metadata_exhausted());
            assert_eq!((budget.required, budget.supplied), (n, n - 1));
        } else {
            assert_eq!(err.stage(), InitStage::Alignment);
            assert_eq!(err.alloc_error(), AllocError::unsupported_layout());
            assert_eq!(budget.supplied, 1);
        }
        let (source, input) = err.into_parts();
        assert!(!source.is_leased());
        assert_eq!(input.into_buffer().as_mut_ptr(), start);
    }
    let result = Buddy::try_new_in(data.source(), g, Inline::<1, 63, 9>::new());
    assert_eq!(
        result.err().expect("short stride").stage(),
        InitStage::Bitmap
    );
    let result = Buddy::try_new_in(data.source(), g, Inline::<1, 64, 8>::new());
    assert_eq!(result.err().expect("short heads").stage(), InitStage::Heads);
    let result = Buddy::try_new_in(data.source(), g, Inline::<2, 64, 9>::new());
    assert_eq!(
        result.err().expect("different N").stage(),
        InitStage::RootCount
    );
    let b = Buddy::try_new_in(data.source(), g, Borrowed::<Native>::new(&mut table.0))
        .expect("extra bytes");
    assert_eq!(b.metadata_usage().reserved_bytes, 4096);
    let SourceOutcome::Released((_, input)) = b.try_into_parts() else {
        panic!("released")
    };
    assert_eq!(input.into_buffer().len(), 4096);
}

struct Counted<A> {
    allocator: A,
    calls: Cell<usize>,
    releases: Cell<usize>,
    original: Cell<Option<(NonNull<u8>, AllocRequest)>>,
    fail: bool,
}

// SAFETY: The private fixture delegates all pointer guarantees, tracks at
// most one table owner and injects failure before the wrapped operation.
unsafe impl<A: Release> Allocate for Counted<A> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.calls.set(self.calls.get() + 1);
        if self.fail {
            return Err(AllocError::backend(BackendDomain::posix_errno(), -75));
        }
        if self.original.get().is_some() {
            return Err(AllocError::exhausted());
        }
        let p = self.allocator.try_allocate(goal)?;
        self.original.set(Some((p.pointer(), p.request())));
        Ok(p)
    }
}

// SAFETY: Only the original pointer and request are passed back.
unsafe impl<A: Release> Release for Counted<A> {
    unsafe fn release(&self, p: LiveBlock) {
        if self.original.take() != Some((p.pointer(), p.request())) {
            abort()
        }
        self.releases.set(self.releases.get() + 1);
        // SAFETY: Matched both the original pointer and the unrounded request.
        unsafe { self.allocator.release(p) }
    }
}

struct NoLease<'a>(&'a Cell<usize>);

// SAFETY: This source cannot publish any lease.
unsafe impl ExtentSource for NoLease<'_> {
    fn try_acquire(&mut self, _: AllocRequest) -> Result<Extent, SourceError> {
        self.0.set(self.0.get() + 1);
        Err(SourceError::Backend {
            domain: BackendDomain::posix_errno(),
            code: -75,
        })
    }

    unsafe fn release_extent(&mut self, _: Extent) {}
}

#[test]
fn data_and_metadata_errors_keep_namespace_and_roll_back_exactly_once() {
    let mut table = Page::new();
    let mut data = Page::new();
    let g = geometry(12, 4, 1);
    let mut meta = Counted {
        allocator: Buddy::try_new_in(table.source(), g, Inline4K::new()).expect("independent"),
        calls: Cell::new(0),
        releases: Cell::new(0),
        original: Cell::new(None),
        fail: true,
    };
    let attempts = Cell::new(0);
    let backend = AllocError::backend(BackendDomain::posix_errno(), -75);
    for stage in [InitStage::Metadata, InitStage::Source] {
        let err = Buddy::try_new_in(NoLease(&attempts), g, Allocated::<_, Native>::new(&meta))
            .err()
            .expect("injected");
        assert_eq!(err.stage(), stage);
        assert_eq!(err.alloc_error(), backend);
        let (_, input) = err.into_parts();
        assert!(eq(input.into_allocator(), &meta));
        assert_eq!(attempts.get(), usize::from(!meta.fail));
        assert_eq!(meta.releases.get(), attempts.get());
        assert_eq!(meta.allocator.live_blocks(), 0);
        meta.fail = false;
    }
    let bad = geometry(12, 2, 1);
    let err = Buddy::try_new_in(NoLease(&attempts), bad, Allocated::<_, Index32>::new(&meta))
        .err()
        .expect("invalid encoding");
    assert_eq!(err.stage(), InitStage::Layout);
    assert_eq!(meta.calls.get(), 2);
    assert_eq!(attempts.get(), 1);
    for leave_live in [false, true] {
        let before = meta.calls.get();
        let released = meta.releases.get();
        let mut b =
            Buddy::try_new_in(data.source(), g, Allocated::<_, Index32>::new(&meta)).expect("bind");
        let u = b.metadata_usage();
        assert_eq!(u.kind, StorageKind::Allocated);
        assert_eq!(
            *meta.original.get().expect("one table").1.layout(),
            u.plan.layout
        );
        for _ in 0..3 {
            let r = request(8, 8);
            let p = b.try_allocate(r.exact()).expect("allocated");
            // SAFETY: Unique owner and original request.
            unsafe { b.release(p) };
            assert_eq!(b.try_trim(1), Ok(TrimReport::new(4096, 1)));
        }
        if leave_live {
            let _p = b.try_allocate(request(8, 8).exact()).expect("live");
            drop(b);
        } else {
            let SourceOutcome::Released((src, policy)) = b.try_into_parts() else {
                panic!("released")
            };
            assert!(!src.is_leased());
            assert!(eq(policy.into_allocator(), &meta));
        }
        assert_eq!(meta.calls.get(), before + 1);
        assert_eq!(meta.releases.get(), released + 1);
        assert_eq!(meta.allocator.live_blocks(), 0);
    }
}

#[test]
fn failed_resize_preserves_the_owner_and_its_contents() {
    let mut data = Page::new();
    let g = geometry(8, 3, 2);
    let b = Buddy::try_new_in(data.source(), g, Inline::<2, 8, 6, Index32>::new())
        .expect("one source lease");
    let r = request(128, 8);
    let mut p = b.try_allocate(r.exact()).expect("live");
    let range = ResizeRange {
        source_offset: 0,
        destination_offset: 0,
        len: 128,
    };
    // SAFETY: p covers all 128 bytes; the failed move retains ownership.
    unsafe {
        p.pointer().write_bytes(0x5a, 128);
        assert_eq!(
            b.try_resize(&mut p, request(256, 16).exact(), &[range]),
            Err(AllocError::exhausted())
        );
        for i in 0..128 {
            assert_eq!(p.pointer().add(i).read(), 0x5a);
        }
        b.release(p);
    }
    assert_eq!(b.live_blocks(), 0);
}

#[test]
fn same_order_changes_alignment_but_reordering_requires_another_block() {
    let mut data = Page::new();
    let b = Buddy::try_new_in(data.source(), geometry(5, 4, 1), Inline::<1, 1, 2>::new())
        .expect("one block");
    let old = request(17, 1);
    let grow = request(24, 8);
    let shrink = request(17, 16);
    let align = request(17, 32);
    let mut p = b.try_allocate(old.exact()).expect("sole owner");
    let byte = |from, to| ResizeRange {
        source_offset: from,
        destination_offset: to,
        len: 1,
    };
    let keep = [byte(1, 1), byte(16, 16)];
    // SAFETY: The two initialized bytes are disjoint and fit every layout.
    // Each success replaces the owner, each refusal preserves it.
    unsafe {
        p.pointer().add(1).write(7);
        p.pointer().add(16).write(8);
        let before = p.pointer();
        b.try_resize(
            &mut p,
            grow.exact(),
            &[
                byte(1, 1),
                byte(16, 16),
                ResizeRange {
                    source_offset: 17,
                    destination_offset: 24,
                    len: 0,
                },
            ],
        )
        .expect("same-order growth");
        assert_eq!(p.pointer(), before);
        b.try_resize(&mut p, shrink.exact(), &keep)
            .expect("same-order shrink");
        b.try_resize(&mut p, align.exact(), &keep)
            .expect("increased alignment");
        assert_eq!(p.pointer(), before);
        assert_eq!(
            b.try_resize(&mut p, align.exact(), &[byte(1, 16), byte(16, 1)]),
            Err(AllocError::exhausted())
        );
        assert_eq!(
            b.try_resize(&mut p, request(16, 1).exact(), &[byte(1, 1)]),
            Err(AllocError::exhausted())
        );
        assert_eq!(
            (p.pointer().add(1).read(), p.pointer().add(16).read()),
            (7, 8)
        );
        b.release(p);
    }
    assert_eq!(b.live_blocks(), 0);
}

#[test]
fn same_layout_swap_and_lower_order_shrink_use_disjoint_replacements() {
    let mut data = Page::new();
    let b = Buddy::try_new_in(data.source(), geometry(6, 4, 1), Inline::<1, 1, 3>::new())
        .expect("two blocks");
    let r = request(17, 1);
    let tiny = request(16, 1);
    let mut p = b.try_allocate(r.exact()).expect("first block");
    let byte = |from, to| ResizeRange {
        source_offset: from,
        destination_offset: to,
        len: 1,
    };
    // SAFETY: Both initialized bytes are mapped exactly once in each operation.
    unsafe {
        p.pointer().write(7);
        p.pointer().add(1).write(8);
        let before = p.pointer();
        b.try_resize(&mut p, r.exact(), &[byte(0, 1), byte(1, 0)])
            .expect("swap in another block");
        assert_ne!(p.pointer(), before);
        let before = p.pointer();
        b.try_resize(&mut p, tiny.exact(), &[byte(0, 0), byte(1, 1)])
            .expect("smaller order");
        assert_ne!(p.pointer(), before);
        assert_eq!((p.pointer().read(), p.pointer().add(1).read()), (8, 7));
        b.release(p);
    }
    let whole = request(64, 64);
    let block = b
        .try_allocate(whole.exact())
        .expect("both classes coalesced");
    // SAFETY: Unique owner of the entire root.
    unsafe { b.release(block) };
}

struct Hooks<T> {
    engine: RefCell<Weak<T>>,
    pending: Cell<Option<LiveBlock>>,
    nested: Cell<Option<AllocError>>,
    resize: Cell<Option<AllocError>>,
    releases: Cell<usize>,
}

struct ReleasingSource<'a> {
    hooks: Rc<Hooks<Buddy<Self, Inline<2, 4, 5>>>>,
    first: BufferSource<'a>,
    second: BufferSource<'a>,
    initial: usize,
}

// SAFETY: The two buffers are disjoint. A callback releases only a previously
// issued allocation, not its lease. The new lease is still unpublished.
unsafe impl ExtentSource for ReleasingSource<'_> {
    fn try_acquire(&mut self, r: AllocRequest) -> Result<Extent, SourceError> {
        if !self.first.is_leased() {
            return self.first.try_acquire(r);
        }
        let lease = self.second.try_acquire(r)?;
        if let Some(mut p) = self.hooks.pending.take() {
            let b = self.hooks.engine.borrow().upgrade().expect("live engine");
            self.hooks.nested.set(b.try_allocate(r.exact()).err());
            // SAFETY: This callback owns the pending root with its original
            // request. The busy attempt must leave that exact owner intact.
            unsafe {
                let smaller = request(200, 8);
                match b.try_resize(&mut p, smaller.exact(), &[]) {
                    Ok(()) => b.release(p),
                    Err(error) => {
                        self.hooks.resize.set(Some(error));
                        b.release(p);
                    }
                }
            }
        }
        Ok(lease)
    }

    unsafe fn release_extent(&mut self, e: Extent) {
        let issuer = if e.base().addr().get() == self.initial {
            &mut self.first
        } else {
            &mut self.second
        };
        // SAFETY: The stable whole lease is returned to its original issuer.
        unsafe { issuer.release_extent(e) };
        self.hooks.releases.set(self.hooks.releases.get() + 1);
    }
}

#[test]
fn one_live_block_per_root_is_not_one_live_block_per_instance() {
    let mut first = Page::new();
    let mut second = Page::new();
    let hooks = Rc::new(Hooks {
        engine: RefCell::new(Weak::new()),
        pending: Cell::new(None),
        nested: Cell::new(None),
        resize: Cell::new(None),
        releases: Cell::new(0),
    });
    let source = ReleasingSource {
        hooks: hooks.clone(),
        initial: first.0.as_ptr().addr(),
        first: first.source(),
        second: second.source(),
    };
    let mut table = Page::new();
    let mut buddy = Buddy::try_new_in(
        source,
        geometry(10, 4, 2),
        Borrowed::<Index16>::new(&mut table.0),
    )
    .expect("two compact roots");
    let half = request(512, 8).exact();
    let first = buddy.try_allocate(half).expect("first");
    let peer = buddy.try_allocate(half).expect("peer");
    let other = buddy.try_allocate(half).expect("second");
    let last = buddy.try_allocate(half).expect("last");
    let second_base = other.pointer();
    assert_eq!(buddy.root_count(), 2);
    // SAFETY: Each record was issued above, without borrows or live values.
    unsafe {
        buddy.release(peer);
        buddy.release(other);
        // Same order has free members from two roots. This merge must
        // unlink the first root's buddy without losing the second's.
        buddy.release(first);
    }
    let again = buddy.try_allocate(half).expect("other surviving half");
    assert_eq!(again.pointer(), second_base);
    // SAFETY: Both current records belong to this instance. The final
    // release merges the right child with its left sibling next to a free root.
    unsafe {
        buddy.release(again);
        buddy.release(last);
    }
    assert_eq!(buddy.live_blocks(), 0);
    // Each 1 KiB root was backed by a complete independent 4 KiB lease.
    assert_eq!(buddy.try_trim(usize::MAX), Ok(TrimReport::new(8192, 2)));
    assert_eq!(hooks.releases.get(), 2);
}

#[test]
fn acquisition_callback_releases_old_block_and_rejects_nested_allocation() {
    let mut first = Page::new();
    let mut second = Page::new();
    let hooks = Rc::new(Hooks {
        engine: RefCell::new(Weak::new()),
        pending: Cell::new(None),
        nested: Cell::new(None),
        resize: Cell::new(None),
        releases: Cell::new(0),
    });
    let source = ReleasingSource {
        hooks: hooks.clone(),
        initial: first.0.as_ptr().addr(),
        first: first.source(),
        second: second.source(),
    };
    let b = Rc::new(Buddy::try_new_in(source, geometry(8, 4, 2), Inline::new()).expect("initial"));
    *hooks.engine.borrow_mut() = Rc::downgrade(&b);
    let r = request(256, 256);
    let first = b.try_allocate(r.exact()).expect("root");
    let before = first.pointer();
    hooks.pending.set(Some(first));
    let recycled = b.try_allocate(r.exact()).expect("reuse");
    assert_eq!(before, recycled.pointer());
    assert_eq!(hooks.nested.get(), Some(AllocError::would_block()));
    assert_eq!(hooks.resize.get(), Some(AllocError::would_block()));
    assert_eq!(b.root_count(), 1);
    assert_eq!(hooks.releases.get(), 1);
    // SAFETY: This is the newly reacquired root owner.
    unsafe { b.release(recycled) };
    drop(b);
    assert_eq!(hooks.releases.get(), 2);
}

#[test]
fn metered_inline_and_borrowed_charge_actual_capacity_until_unbinding() {
    let mut data = Page::new();
    let mut mem = Page::new();
    let g = geometry(8, 4, 1);
    let minimum = g
        .metadata_plan::<Native>()
        .expect("native layout")
        .layout
        .size();
    let book = Book::<2>::new(BudgetLimits::unlimited());
    let leases = book.bind::<Lease>().expect("lease slot");
    let directory = book.bind::<Metadata>().expect("directory slot");
    let mut engine = Buddy::try_new_in(
        BudgetedExtents::new(data.source(), &leases),
        g,
        BudgetedDirectory::new(Inline::<1, 64, 10>::new(), &directory),
    )
    .expect("valid binding");
    let usage = engine.metadata_usage();
    assert!(usage.reserved_bytes > minimum);
    assert_eq!(book.snapshot().metadata().held, usage.reserved_bytes);
    assert_eq!(engine.capacity(), 256);
    assert_eq!(book.snapshot().retained().held, 4096);
    assert_eq!(engine.try_trim(1), Ok(TrimReport::new(4096, 1)));
    assert_eq!(book.snapshot().metadata().held, usage.reserved_bytes);
    assert_eq!(book.snapshot().retained().held, 0);
    let r = request(64, 8);
    let p = engine.try_allocate(r.exact()).expect("space available");
    assert_eq!(book.snapshot().retained().held, 4096);
    // SAFETY: The newly acquired root's only live block.
    unsafe { engine.release(p) };
    drop(engine);
    assert_eq!(book.snapshot().metadata().charged, 0);
    assert_eq!(book.snapshot().retained().charged, 0);

    for limit in [4095, 4096] {
        let book = Book::<1>::new(BudgetLimits::unlimited().with_metadata(limit));
        let policy = BudgetedDirectory::new(
            Borrowed::<Native>::new(&mut mem.0),
            book.bind::<Metadata>().expect("directory slot"),
        );
        let (source, policy) = match Buddy::try_new_in(data.source(), g, policy) {
            Ok(engine) => {
                assert_eq!(limit, 4096);
                assert_eq!(book.snapshot().metadata().held, 4096);
                let SourceOutcome::Released(parts) = engine.try_into_parts() else {
                    panic!("idle")
                };
                parts
            }
            Err(e) => {
                assert_eq!(limit, 4095);
                assert_eq!(e.stage(), InitStage::Metadata);
                assert_eq!(e.alloc_error(), AllocError::quota_exceeded());
                e.into_parts()
            }
        };
        assert_eq!(book.snapshot().metadata().charged, 0);
        assert!(!source.is_leased());
        assert_eq!(policy.into_parts().0.into_buffer().len(), 4096);
    }
}

#[test]
fn metered_allocated_releases_the_original_table_when_first_root_is_refused() {
    let mut table = Page::new();
    let mut data = Page::new();
    let g = geometry(12, 4, 1);
    let cost = g
        .metadata_plan::<Native>()
        .expect("native layout")
        .layout
        .size();
    let meta = Counted {
        allocator: Buddy::try_new_in(table.source(), g, Inline4K::new()).expect("separate domain"),
        calls: Cell::new(0),
        releases: Cell::new(0),
        original: Cell::new(None),
        fail: false,
    };
    for limit in [cost - 1, cost] {
        let book = Book::<2>::new(
            BudgetLimits::unlimited()
                .with_metadata(limit)
                .with_retained(4095),
        );
        let source = BudgetedExtents::new(data.source(), book.bind::<Lease>().expect("lease slot"));
        let policy = BudgetedDirectory::new(
            Allocated::<_, Native>::new(&meta),
            book.bind::<Metadata>().expect("directory slot"),
        );
        let e = Buddy::try_new_in(source, g, policy)
            .err()
            .expect("first layer or first root");
        assert_eq!(e.alloc_error(), AllocError::quota_exceeded());
        assert_eq!(
            e.stage(),
            if limit == cost {
                InitStage::Source
            } else {
                InitStage::Metadata
            }
        );
        assert_eq!(meta.calls.get(), usize::from(limit == cost));
        assert_eq!(meta.releases.get(), meta.calls.get());
        assert_eq!(meta.allocator.live_blocks(), 0);
        assert_eq!(
            book.snapshot().metadata().peak_held,
            if limit == cost { cost } else { 0 }
        );
        assert_eq!(book.snapshot().metadata().charged, 0);
        assert_eq!(book.snapshot().retained().charged, 0);
        let (source, policy) = e.into_parts();
        assert!(eq(policy.into_parts().0.into_allocator(), &meta));
        let SourceOutcome::Released((buffer, _)) = source.try_into_parts() else {
            panic!("idle")
        };
        assert!(!buffer.is_leased());
    }
}

#[test]
fn metered_invalid_geometry_and_short_input_are_not_quota_failures() {
    let g = geometry(12, 4, 1);
    let mut data = Page::new();
    let mut mem = Page::new();
    let book = Book::<1>::new(BudgetLimits::unlimited().with_metadata(0));
    let port = book.bind::<Metadata>().expect("directory port");
    let inline = BudgetedDirectory::new(Inline::<1, 63, 9>::new(), &port);
    let error = Buddy::try_new_in(data.source(), g, inline)
        .err()
        .expect("insufficient bitmap");
    assert_eq!(error.stage(), InitStage::Bitmap);
    assert_eq!(error.alloc_error(), AllocError::metadata_exhausted());
    let borrowed = BudgetedDirectory::new(Borrowed::<Native>::new(&mut mem.0[..1]), &port);
    let error = Buddy::try_new_in(data.source(), g, borrowed)
        .err()
        .expect("short buffer");
    assert_eq!(error.stage(), InitStage::Buffer);
    assert_eq!(error.alloc_error(), AllocError::metadata_exhausted());
    assert_eq!(book.snapshot().metadata().attempted, 0);
}
