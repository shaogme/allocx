use core::{
    alloc::Layout,
    cell::Cell,
    mem::{MaybeUninit, align_of, size_of},
    ptr::NonNull,
};

use allocx_arena::{Arena, ArenaResetError, Bump, ScopeOutcome, TailReclaim, TailResize};
use allocx_buffer::BufferSource;
use allocx_core::{
    AllocError, AllocErrorKind, AllocRequest, Allocate, BackendDomain, InspectOutput, Release,
    ResizeRange, Trim, TrimReport,
};
use allocx_source::{Extent, ExtentSource, SourceError};

fn request(size: usize, align: usize) -> AllocRequest {
    let layout = match Layout::from_size_align(size, align) {
        Ok(layout) => layout,
        Err(_) => panic!("test layout must be valid"),
    };
    match AllocRequest::try_new(layout) {
        Ok(request) => request,
        Err(_) => panic!("test request must be non-zero"),
    }
}

struct FailingSource {
    error: SourceError,
}

// SAFETY: This fixture always fails before transferring an extent lease.
unsafe impl ExtentSource for FailingSource {
    fn try_acquire(&mut self, _request: AllocRequest) -> Result<Extent, SourceError> {
        Err(self.error)
    }

    unsafe fn release_extent(&mut self, _extent: Extent) {}
}

struct DropMark<'a> {
    drops: &'a Cell<usize>,
}

impl Drop for DropMark<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

#[test]
fn checked_bump_accounts_for_padding_and_reset_requires_no_live_blocks() {
    #[repr(align(128))]
    struct Storage([MaybeUninit<u8>; 512]);

    let mut storage = Storage([const { MaybeUninit::uninit() }; 512]);
    let bytes = match storage.0.get_mut(1..) {
        Some(bytes) => bytes,
        None => panic!("the test slice must have an offset suffix"),
    };
    let mut arena = match Arena::try_new_in(BufferSource::new(bytes), request(256, 1), Bump) {
        Ok(arena) => arena,
        Err(_) => panic!("the extent must fit"),
    };
    let block_request = request(8, 64);
    let pointer = match arena.try_allocate(block_request.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the aligned block must fit"),
    };
    assert_eq!(pointer.pointer().as_ptr().align_offset(64), 0);
    assert!(arena.used() >= 8);
    assert_eq!(
        arena.try_reset(),
        Err(ArenaResetError::OutstandingAllocations)
    );

    let used = arena.used();
    assert_eq!(
        arena.try_allocate(request(500, 1).exact()).err(),
        Some(AllocError::exhausted())
    );
    assert_eq!(arena.used(), used);
    // SAFETY: The pointer is the unique block just returned for this exact request.
    unsafe { arena.release(pointer) };
    assert_eq!(arena.used(), used);
    assert_eq!(arena.try_reset(), Ok(()));
    assert_eq!(arena.used(), 0);
}

#[test]
fn failed_initialization_returns_its_source_for_retry() {
    let mut storage: [MaybeUninit<u8>; 0] = [];
    let error = match Arena::try_new_in(BufferSource::new(&mut storage), request(1, 1), Bump) {
        Ok(_) => panic!("an empty buffer cannot create an arena"),
        Err(error) => error,
    };
    assert_eq!(error.alloc_error(), AllocError::exhausted());
    assert_eq!(error.error().to_string(), "extent source exhausted");
    let source = error.into_source();
    assert_eq!(source.capacity(), 0);
}

#[test]
fn source_backend_domain_and_code_survive_arena_error_mapping() {
    let domain = BackendDomain::posix_errno();
    let source_error = SourceError::Backend { domain, code: -19 };
    let error = match Arena::try_new_in(
        FailingSource {
            error: source_error,
        },
        request(8, 8),
        Bump,
    ) {
        Ok(_) => panic!("the fixture always fails to acquire an extent"),
        Err(error) => error,
    };
    assert_eq!(error.error(), source_error);
    let alloc_error = error.alloc_error();
    assert_eq!(alloc_error.kind(), AllocErrorKind::Backend);
    assert_eq!(
        alloc_error
            .final_cause()
            .backend()
            .map(|backend| backend.domain()),
        Some(domain)
    );
    assert_eq!(
        alloc_error
            .final_cause()
            .backend()
            .map(|backend| backend.code()),
        Some(-19)
    );
}

#[test]
fn forgotten_block_keeps_the_region_unresettable() {
    let mut storage = [const { MaybeUninit::uninit() }; 128];
    let mut arena = match Arena::try_new_in(BufferSource::new(&mut storage), request(128, 1), Bump)
    {
        Ok(arena) => arena,
        Err(_) => panic!("the extent must fit"),
    };
    let _pointer = match arena.try_allocate(request(16, 8).exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the allocation must fit"),
    };
    let used = arena.used();
    assert_eq!(
        arena.try_reset(),
        Err(ArenaResetError::OutstandingAllocations)
    );
    assert_eq!(arena.used(), used);
}

struct CountingSource<'a> {
    inner: BufferSource<'a>,
    releases: &'a Cell<usize>,
    drops: &'a Cell<usize>,
}

impl Drop for CountingSource<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

// SAFETY: The wrapper delegates every extent lease to its exclusive BufferSource and preserves
// that source's exact ownership and lifetime guarantees.
unsafe impl ExtentSource for CountingSource<'_> {
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError> {
        self.inner.try_acquire(request)
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        // SAFETY: Arena returns the exact unique lease acquired by the delegated source.
        unsafe { self.inner.release_extent(extent) };
        self.releases.set(self.releases.get() + 1);
    }
}

#[test]
fn arena_returns_extent_once_only_when_no_block_is_live() {
    let releases = Cell::new(0);
    let drops = Cell::new(0);
    {
        let mut storage = [const { MaybeUninit::uninit() }; 128];
        let source = CountingSource {
            inner: BufferSource::new(&mut storage),
            releases: &releases,
            drops: &drops,
        };
        let arena = match Arena::try_new_in(source, request(128, 1), Bump) {
            Ok(arena) => arena,
            Err(_) => panic!("the extent must fit"),
        };
        drop(arena);
    }
    assert_eq!(releases.get(), 1);
    assert_eq!(drops.get(), 1);

    let mut storage = [const { MaybeUninit::uninit() }; 128];
    let source = CountingSource {
        inner: BufferSource::new(&mut storage),
        releases: &releases,
        drops: &drops,
    };
    let arena = match Arena::try_new_in(source, request(128, 1), Bump) {
        Ok(arena) => arena,
        Err(_) => panic!("the extent must fit"),
    };
    let _pointer = match arena.try_allocate(request(8, 8).exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the block must fit"),
    };
    drop(arena);
    assert_eq!(releases.get(), 1);
    assert_eq!(drops.get(), 2);
}

#[test]
fn reset_reuses_released_bytes_without_running_element_destructors() {
    let mut storage = [const { MaybeUninit::uninit() }; 128];
    let mut arena = match Arena::try_new_in(BufferSource::new(&mut storage), request(128, 1), Bump)
    {
        Ok(arena) => arena,
        Err(_) => panic!("the extent must fit"),
    };
    let drops = Cell::new(0);
    let block_request = request(size_of::<DropMark<'_>>(), align_of::<DropMark<'_>>());
    let pointer = match arena.try_allocate(block_request.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the block must fit"),
    };
    // SAFETY: The block has the exact size and alignment of DropMark and has one raw owner.
    unsafe {
        pointer
            .pointer()
            .cast::<DropMark<'_>>()
            .as_ptr()
            .write(DropMark { drops: &drops })
    };
    // SAFETY: The raw block is uniquely owned; intentionally skipping Drop is equivalent to
    // forgetting the value before ending its byte allocation.
    unsafe { arena.release(pointer) };
    assert_eq!(arena.try_reset(), Ok(()));
    assert_eq!(drops.get(), 0);
}

#[test]
fn inspect_reports_live_blocks_and_retained_capacity_without_estimating_requests() {
    let mut storage = [const { MaybeUninit::uninit() }; 64];
    let arena = Arena::try_new_in(BufferSource::new(&mut storage), request(64, 1), Bump)
        .unwrap_or_else(|_| panic!("the extent must fit"));
    let _pointer = arena
        .try_allocate(request(8, 8).exact())
        .unwrap_or_else(|error| panic!("the block must fit: {error}"));
    let mut nodes = [None; 1];
    let mut counters = [None; 0];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    output.capture(&arena);
    let stats = output
        .nodes()
        .first()
        .and_then(Option::as_ref)
        .map(|node| node.stats());
    assert_eq!(stats.map(|stats| stats.live_blocks()), Some(Some(1)));
    assert_eq!(stats.map(|stats| stats.live_requested_bytes()), Some(None));
    assert_eq!(stats.map(|stats| stats.retained_bytes()), Some(Some(64)));
}

#[repr(align(64))]
struct Region([MaybeUninit<u8>; 256]);

fn region() -> Region {
    Region([MaybeUninit::uninit(); 256])
}

fn mapping(source_offset: usize, destination_offset: usize, len: usize) -> ResizeRange {
    ResizeRange {
        source_offset,
        destination_offset,
        len,
    }
}

#[test]
fn padding_narrow_reborrow_alignment_and_failed_growth_preserve_the_tail() {
    let mut region = region();
    let mut arena = Arena::try_new_in(
        BufferSource::new(&mut region.0[1..]),
        request(1, 1),
        TailReclaim,
    )
    .ok()
    .expect("arena");
    let a = arena.try_allocate(request(3, 1).exact()).expect("prefix");
    let mut b = arena.try_allocate(request(12, 4).exact()).expect("tail");
    assert_eq!(arena.used(), 15);
    // SAFETY: Both live blocks are nonoverlapping; a's reference remains
    // live while b is first reborrowed for its old extent, then enlarged.
    unsafe {
        a.pointer().write(77);
        let witness = &*a.pointer().as_ptr();
        b.pointer().write(22);
        b.pointer().add(11).write(33);
        let borrowed =
            NonNull::from(&mut *b.pointer().cast::<[MaybeUninit<u8>; 12]>().as_ptr()).cast::<u8>();
        let maps = [mapping(0, 0, 1), mapping(11, 11, 1), mapping(12, 252, 0)];
        arena
            .try_resize(&mut b, request(252, 1).exact(), &maps)
            .expect("last byte fits");
        assert_eq!(b.pointer(), borrowed);
        b.pointer().add(251).write(44);
        assert_eq!(arena.used(), 255);
        assert_eq!(*witness, 77);
        let maps = [mapping(0, 0, 1), mapping(11, 11, 1), mapping(251, 251, 1)];
        assert_eq!(
            arena.try_resize(&mut b, request(253, 1).exact(), &maps),
            Err(AllocError::exhausted())
        );
        assert_eq!(
            [
                b.pointer().read(),
                b.pointer().add(11).read(),
                b.pointer().add(251).read()
            ],
            [22, 33, 44]
        );
        assert_eq!(
            arena.try_reset(),
            Err(ArenaResetError::OutstandingAllocations)
        );
        arena
            .try_resize(&mut b, request(12, 4).exact(), &maps[..2])
            .expect("actual address is four-aligned");
        assert_eq!(b.pointer(), borrowed);
        assert_eq!(arena.used(), 15);
        arena
            .try_resize(&mut b, request(12, 64).exact(), &maps[..2])
            .expect("stronger alignment moves");
        assert_ne!(b.pointer(), borrowed);
        let aligned = b.pointer();
        assert_eq!(arena.used(), 75);
        arena
            .try_resize(&mut b, request(20, 64).exact(), &maps[..2])
            .expect("new candidate");
        assert_eq!(b.pointer(), aligned);
        assert_eq!([b.pointer().read(), b.pointer().add(11).read()], [22, 33]);
        arena.release(b);
        assert_eq!(arena.used(), 15);
        arena.release(a);
    }
    assert_eq!((arena.used(), arena.live_blocks()), (15, 0));
    arena.try_reset().expect("all released");
    assert_eq!(arena.used(), 0);
}

#[test]
fn same_size_swap_is_simultaneous_or_fails_atomically() {
    for size in [8, 16] {
        let mut region = region();
        let arena = Arena::try_new_in(
            BufferSource::new(&mut region.0[..size]),
            request(size, 4),
            TailResize,
        )
        .ok()
        .expect("arena");
        let r = request(8, 4);
        let mut p = arena.try_allocate(r.exact()).expect("two values");
        let before = p.pointer();
        let swap = [mapping(0, 4, 4), mapping(4, 0, 4)];
        // SAFETY: Two initialized u32s are transferred whole. All accesses
        // after a successful resize use its new owner, never the old one.
        unsafe {
            p.pointer().cast::<[u32; 2]>().write([11, 22]);
            let result = arena.try_resize(&mut p, r.exact(), &swap);
            if size == 8 {
                assert_eq!(result, Err(AllocError::exhausted()));
                assert_eq!(p.pointer().cast::<[u32; 2]>().read(), [11, 22]);
                arena
                    .try_resize(&mut p, request(4, 4).exact(), &[])
                    .expect("candidate survives failure");
                assert_eq!(p.pointer(), before);
                arena.release(p);
                assert_eq!(arena.used(), 4);
            } else {
                result.expect("disjoint replacement");
                assert_ne!(p.pointer(), before);
                assert_eq!(p.pointer().cast::<[u32; 2]>().read(), [22, 11]);
                arena.release(p);
                assert_eq!(arena.used(), 16);
            }
        }
        assert_eq!(arena.live_blocks(), 0);
    }
}

#[test]
fn a_one_step_reclaim_never_resurrects_the_preceding_block() {
    for reverse in [false, true] {
        let mut region = region();
        let arena = Arena::try_new_in(BufferSource::new(&mut region.0), request(1, 1), TailReclaim)
            .ok()
            .expect("arena");
        let r = request(3, 1);
        let mut a = Some(arena.try_allocate(r.exact()).expect("first"));
        let mut b = arena.try_allocate(request(12, 16).exact()).expect("padded");
        assert_eq!(arena.used(), 28);
        // SAFETY: Unique live blocks released in either order. Empty maps
        // preserve no values; the new allocation is the only tail owner.
        unsafe {
            if !reverse {
                arena.release(a.take().expect("first owner"));
            }
            let before = b.pointer();
            arena
                .try_resize(&mut b, request(20, 16).exact(), &[])
                .expect("grow");
            assert_eq!(b.pointer(), before);
            assert_eq!(arena.used(), 36);
            b.pointer().as_ptr().write_bytes(0xcc, 20);
            arena.release(b);
            assert_eq!(arena.used(), 3);
            if reverse {
                arena.release(a.take().expect("first owner"));
            }
            assert_eq!(arena.used(), 3);
            let reused = arena
                .try_allocate_zeroed(request(20, 16).exact())
                .expect("reused");
            assert_eq!(reused.pointer(), before);
            assert_eq!(reused.pointer().cast::<[u8; 20]>().read(), [0; 20]);
            arena.release(reused);
        }
        assert_eq!((arena.used(), arena.live_blocks()), (3, 0));
    }
}

#[test]
fn the_one_tail_record_does_not_scale_with_the_directory() {
    fn measure<const N: usize>() -> usize {
        type Source = BufferSource<'static>;
        let base = Arena::<Source, Bump, N>::metadata_layout().size();
        let resize = Arena::<Source, TailResize, N>::metadata_layout().size();
        let reclaim = Arena::<Source, TailReclaim, N>::metadata_layout().size();
        let b = size_of::<Arena<Source, Bump, N>>();
        let t = size_of::<Arena<Source, TailReclaim, N>>();
        assert_eq!(resize, reclaim);
        assert_eq!(size_of::<Arena<Source, TailResize, N>>(), t);
        assert_eq!(t - b, resize - base);
        println!("N={N}: Bump {b}/{base}, tail {t}/{reclaim}");
        resize - base
    }
    let delta = measure::<1>();
    assert!(delta > 0);
    assert_eq!(measure::<4>(), delta);
    assert_eq!(measure::<16>(), delta);
}

struct Variable<'a> {
    source: BufferSource<'a>,
    lease: Option<Extent>,
    returns: &'a Cell<usize>,
}

// SAFETY: At most one sublease at a time, using a prefix of the sole
// BufferSource lease. The entire original lease is retained until return.
unsafe impl ExtentSource for Variable<'_> {
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError> {
        let length = if self.returns.get() == 1 { 32 } else { 128 };
        if request.layout().size() > length {
            return Err(SourceError::Exhausted);
        }
        let extent = self.source.try_acquire(request)?;
        let len = length.min(extent.len());
        // SAFETY: No address change; this prefix fits the unique live lease.
        let shortened =
            unsafe { Extent::from_raw_parts(extent.base(), len, extent.align()) }.expect("prefix");
        self.lease = Some(extent);
        Ok(shortened)
    }

    unsafe fn release_extent(&mut self, _: Extent) {
        if let Some(extent) = self.lease.take() {
            // SAFETY: The caller has finished with the sole derived sublease.
            unsafe { self.source.release_extent(extent) };
            self.returns.set(self.returns.get() + 1);
        }
    }
}

#[test]
fn reacquiring_the_same_address_rechecks_lease_length_and_returns_failed_fit() {
    let mut region = region();
    let returns = Cell::new(0);
    let source = Variable {
        source: BufferSource::new(&mut region.0),
        lease: None,
        returns: &returns,
    };
    let mut arena = Arena::try_new_in(source, request(16, 1), TailReclaim)
        .ok()
        .expect("arena");
    let r = request(96, 1);
    let old = arena.try_allocate(r.exact()).expect("original");
    let before = old.pointer();
    // SAFETY: No references into this unique block.
    unsafe { arena.release(old) };
    assert_eq!(arena.try_trim(0), Ok(TrimReport::default()));
    assert_eq!(arena.try_trim(1), Ok(TrimReport::new(128, 1)));
    assert_eq!(
        arena.try_allocate(r.exact()).err(),
        Some(AllocError::exhausted())
    );
    assert_eq!((arena.capacity(), arena.live_blocks()), (0, 0));
    assert_eq!(returns.get(), 2);
    let fresh = arena.try_allocate(r.exact()).expect("longer");
    assert_eq!(fresh.pointer(), before);
    // SAFETY: Only the newest allocation is accessed after reacquisition.
    unsafe {
        fresh.pointer().add(95).write(1);
        arena.release(fresh)
    };
    assert_eq!(arena.try_trim(1), Ok(TrimReport::new(128, 1)));
    assert_eq!(returns.get(), 3);
}

#[cfg(all(feature = "inspect-ext", feature = "diagnostic-events"))]
#[test]
fn detail_padding_is_rewound_with_scope_and_reset() {
    use allocx_arena::diag::{DEAD, PADDING, REQUESTED, USED};
    use allocx_core::{
        Inspect,
        diagnostics::{DiagnosticRequest, Reading},
    };
    #[repr(align(64))]
    struct Bytes([MaybeUninit<u8>; 512]);
    let mut s = Bytes([MaybeUninit::uninit(); 512]);
    let mut arena = Arena::try_new_in(
        BufferSource::new(&mut s.0[1..]),
        request(256, 1),
        TailReclaim,
    )
    .unwrap_or_else(|_| panic!("arena"));
    let req = request(5, 8);
    let p = arena.try_allocate(req.exact()).expect("parent");
    let check = |used, live, pad, dead, a: &dyn Inspect| {
        let mut nodes = [None];
        let mut d = [None; 4];
        let defs = [USED, REQUESTED, PADDING, DEAD];
        let mut out = InspectOutput::with_diagnostics(
            &mut nodes,
            &mut [],
            &mut d,
            DiagnosticRequest::selected(&defs).with_scan_budget(1),
        )
        .expect("out");
        out.capture(a);
        for (def, value) in [
            (&USED, used),
            (&REQUESTED, live),
            (&PADDING, pad),
            (&DEAD, dead),
        ] {
            assert_eq!(
                out.diagnostics()
                    .iter()
                    .flatten()
                    .find(|r| r.def == def)
                    .expect("field")
                    .value,
                Reading::Exact(value)
            );
        }
    };
    check(12, 5, 7, 0, &arena);
    let _ = arena
        .try_scope(|inner| {
            let c = inner.try_allocate(req.exact()).expect("child");
            // SAFETY: Each unique block is released to its own domain.
            unsafe {
                inner.release(c);
            }
        })
        .expect("scope");
    check(12, 5, 7, 0, &arena);
    // SAFETY: The pre-scope block is still live and uniquely owned.
    unsafe { arena.release(p) };

    arena.try_reset().expect("empty");
    check(0, 0, 0, 0, &arena);
}

#[test]
fn arena_and_scope_with_large_ceiling_expose_only_the_reserved_cursor() {
    let mut bytes = region();
    let mut arena = Arena::try_new_in(BufferSource::new(&mut bytes.0), request(1, 1), TailReclaim)
        .unwrap_or_else(|_| panic!("arena"));
    let old = request(9, 1).with_ceiling(128).expect("ceiling");
    let next = request(17, 1).with_ceiling(128).expect("ceiling");
    let mut block = arena.try_allocate(old).expect("tail");
    assert_eq!(block.granted_len(), 9);
    assert_eq!(arena.used(), 9);
    // SAFETY: A unique uninitialized tail is grown and then returned to its own frame.
    unsafe {
        arena
            .try_resize(&mut block, next, &[])
            .expect("tail growth");
        assert_eq!(block.granted_len(), 17);
        assert_eq!(arena.used(), 17);
        arena.release(block);
    }
    let outcome = arena.try_scope(|frame| {
        let mut child = frame.try_allocate(old).expect("child");
        assert_eq!(child.granted_len(), 9);
        // SAFETY: Only this top frame holds the uninitialized child.
        unsafe {
            frame
                .try_resize(&mut child, next, &[])
                .expect("child grows");
            assert_eq!(child.granted_len(), 17);
            frame.release(child);
        }
    });
    assert_eq!(outcome, Ok(ScopeOutcome::Rewound(())));
    assert_eq!((arena.used(), arena.live_blocks()), (0, 0));
}
