use core::{
    alloc::Layout, cell::Cell, mem::MaybeUninit, ptr::addr_of_mut, slice::from_raw_parts_mut,
};

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline, Inline4K};
use allocx_buffer::BufferSource;
use allocx_core::{AllocError, AllocRequest, Allocate, BackendDomain, InspectOutput, Release};
use allocx_source::{Extent, ExtentSource, SourceError};
use allocx_testkit::{AllocatorFactory, ConformanceOptions, ConformanceRunner};

#[repr(align(1024))]
struct AlignedStorage([MaybeUninit<u8>; 1024]);

#[repr(align(4096))]
struct ConformanceStorage([MaybeUninit<u8>; 4096]);

static mut CONFORMANCE_STORAGE: ConformanceStorage =
    ConformanceStorage([const { MaybeUninit::uninit() }; 4096]);

struct BuddyFactory;

impl AllocatorFactory for BuddyFactory {
    type Allocator = Buddy<BufferSource<'static>, Inline4K>;

    fn create(&mut self) -> Result<Self::Allocator, AllocError> {
        // SAFETY: This factory is used once by its test; no other test accesses this static buffer.
        let storage = unsafe { addr_of_mut!(CONFORMANCE_STORAGE.0) }.cast::<MaybeUninit<u8>>();
        let bytes: &'static mut [MaybeUninit<u8>] = unsafe { from_raw_parts_mut(storage, 4096) };
        Buddy::try_new_in(
            BufferSource::new(bytes),
            Geometry::try_new(
                BuddyOptions {
                    root_order: 12,
                    min_order: 4,
                },
                1,
            )
            .expect("geometry"),
            Inline4K::new(),
        )
        .map_err(|error| error.alloc_error())
    }

    fn supports(&self, layout: Layout) -> bool {
        layout.size() <= 4096 && layout.align() <= 4096
    }
}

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

fn options(root_order: u32) -> BuddyOptions {
    BuddyOptions {
        root_order,
        min_order: 4,
    }
}

struct FailingSource {
    failure: SourceError,
    acquisitions: Cell<usize>,
}

impl FailingSource {
    fn new(failure: SourceError) -> Self {
        Self {
            failure,
            acquisitions: Cell::new(0),
        }
    }
}

// SAFETY: This fixture never returns an extent, so it cannot create an invalid lease.
unsafe impl ExtentSource for FailingSource {
    fn try_acquire(&mut self, _request: AllocRequest) -> Result<Extent, SourceError> {
        self.acquisitions.set(self.acquisitions.get() + 1);
        Err(self.failure)
    }

    unsafe fn release_extent(&mut self, _extent: Extent) {}
}

struct CountingSource<'a> {
    inner: BufferSource<'a>,
    releases: &'a Cell<usize>,
}

// SAFETY: The wrapper delegates acquisition and release to its exclusive BufferSource.
unsafe impl ExtentSource for CountingSource<'_> {
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError> {
        self.inner.try_acquire(request)
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        // SAFETY: Buddy returns the exact unique extent acquired by the delegated source.
        unsafe { self.inner.release_extent(extent) };
        self.releases.set(self.releases.get() + 1);
    }
}

#[test]
fn caller_buffer_preserves_provenance_and_satisfies_large_alignment() {
    fn assert_send<T: Send>() {}

    assert_send::<Buddy<BufferSource<'static>, Inline4K>>();
    let mut storage = AlignedStorage([const { MaybeUninit::uninit() }; 1024]);
    let start = storage.0.as_mut_ptr() as usize;
    let buddy = match Buddy::try_new_in(
        BufferSource::new(&mut storage.0),
        Geometry::try_new(options(10), 1).expect("geometry"),
        Inline4K::new(),
    ) {
        Ok(buddy) => buddy,
        Err(_) => panic!("the aligned caller buffer must fit"),
    };
    let layout = request(13, 256);
    assert_eq!(buddy.capacity(), 1024);

    let pointer = match buddy.try_allocate(layout.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the over-aligned block must fit"),
    };
    let address = pointer.pointer().as_ptr() as usize;
    assert_eq!(pointer.pointer().as_ptr().align_offset(256), 0);
    assert!(address >= start);
    assert!(address + layout.layout().size() <= start + 1024);

    let moved_buddy = buddy;
    // SAFETY: Buddy returned a live writable block covering the exact request.
    unsafe {
        pointer
            .pointer()
            .as_ptr()
            .write_bytes(0xA5, layout.layout().size());
        assert_eq!(pointer.pointer().as_ptr().read(), 0xA5);
        moved_buddy.release(pointer);
    }
    assert_eq!(moved_buddy.live_blocks(), 0);
}

#[test]
fn split_exhaust_coalesce_and_reuse_the_single_root() {
    let mut storage = AlignedStorage([const { MaybeUninit::uninit() }; 1024]);
    let buddy = match Buddy::try_new_in(
        BufferSource::new(&mut storage.0),
        Geometry::try_new(options(8), 1).expect("geometry"),
        Inline4K::new(),
    ) {
        Ok(buddy) => buddy,
        Err(_) => panic!("the caller buffer must fit"),
    };
    let sixty_four = request(64, 16);
    let first = match buddy.try_allocate(sixty_four.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the first block must fit"),
    };
    let second = match buddy.try_allocate(sixty_four.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the second block must fit"),
    };
    let third = match buddy.try_allocate(sixty_four.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the third block must fit"),
    };
    let fourth = match buddy.try_allocate(sixty_four.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the fourth block must fit"),
    };
    assert_eq!(buddy.live_blocks(), 4);
    assert_eq!(
        buddy.try_allocate(request(16, 16).exact()).err(),
        Some(AllocError::exhausted())
    );

    // SAFETY: Both pointers are unique live blocks allocated with this exact request.
    unsafe {
        buddy.release(first);
        buddy.release(second);
    }
    let one_twenty_eight = request(128, 16);
    let merged = match buddy.try_allocate(one_twenty_eight.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("adjacent free buddies must coalesce"),
    };
    assert_eq!(buddy.live_blocks(), 3);

    // SAFETY: These are the unique live allocations and each request matches its allocation.
    unsafe {
        buddy.release(merged);
        buddy.release(third);
        buddy.release(fourth);
    }
    assert_eq!(buddy.live_blocks(), 0);
    let root = match buddy.try_allocate(request(256, 256).exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("all released buddies must merge into the root"),
    };
    assert_eq!(root.pointer().as_ptr().align_offset(256), 0);
}

#[test]
fn unsupported_and_exhausted_requests_leave_existing_blocks_unchanged() {
    let mut storage = AlignedStorage([const { MaybeUninit::uninit() }; 1024]);
    let buddy = match Buddy::try_new_in(
        BufferSource::new(&mut storage.0),
        Geometry::try_new(options(7), 1).expect("geometry"),
        Inline4K::new(),
    ) {
        Ok(buddy) => buddy,
        Err(_) => panic!("the caller buffer must fit"),
    };
    let live_request = request(64, 16);
    let live = match buddy.try_allocate(live_request.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the live block must fit"),
    };
    let second = match buddy.try_allocate(live_request.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the second live block must fit"),
    };
    assert_eq!(
        buddy.try_allocate(request(256, 16).exact()).err(),
        Some(AllocError::unsupported_layout())
    );
    assert_eq!(
        buddy.try_allocate(request(16, 16).exact()).err(),
        Some(AllocError::exhausted())
    );
    assert_eq!(buddy.live_blocks(), 2);

    // SAFETY: Both pointers are unique live blocks for this exact request.
    unsafe {
        buddy.release(live);
        buddy.release(second);
    }
    assert_eq!(buddy.live_blocks(), 0);
}

#[test]
fn invalid_options_are_rejected_before_acquiring_the_source() {
    let source = FailingSource::new(SourceError::Exhausted);
    let error = match Buddy::try_new_in(
        source,
        Geometry::try_new(
            BuddyOptions {
                root_order: 8,
                min_order: 2,
            },
            1,
        )
        .expect("geometry"),
        Inline4K::new(),
    ) {
        Ok(_) => panic!("a minimum block cannot hold its intrusive link"),
        Err(error) => error,
    };
    assert_eq!(error.alloc_error(), AllocError::unsupported_layout());
    assert_eq!(error.into_parts().0.acquisitions.get(), 0);
}

#[test]
fn source_failures_map_to_core_errors_and_return_the_source() {
    let cases = [
        (SourceError::Exhausted, AllocError::exhausted()),
        (SourceError::Unsupported, AllocError::unsupported_layout()),
        (
            SourceError::Backend {
                domain: BackendDomain::posix_errno(),
                code: -17,
            },
            AllocError::backend(BackendDomain::posix_errno(), -17),
        ),
    ];
    for (source_failure, expected) in cases {
        let error = match Buddy::try_new_in(
            FailingSource::new(source_failure),
            Geometry::try_new(options(8), 1).expect("geometry"),
            Inline4K::new(),
        ) {
            Ok(_) => panic!("the fixture always fails to acquire an extent"),
            Err(error) => error,
        };
        assert_eq!(error.alloc_error(), expected);
        assert_eq!(error.into_parts().0.acquisitions.get(), 1);
    }
}

#[test]
fn drop_returns_the_extent_only_when_no_blocks_remain_live() {
    let releases = Cell::new(0);
    let mut storage = AlignedStorage([const { MaybeUninit::uninit() }; 1024]);
    {
        let source = CountingSource {
            inner: BufferSource::new(&mut storage.0),
            releases: &releases,
        };
        let buddy = match Buddy::try_new_in(
            source,
            Geometry::try_new(options(8), 1).expect("geometry"),
            Inline4K::new(),
        ) {
            Ok(buddy) => buddy,
            Err(_) => panic!("the caller buffer must fit"),
        };
        let block_request = request(16, 16);
        let block = match buddy.try_allocate(block_request.exact()) {
            Ok(pointer) => pointer,
            Err(_) => panic!("the block must fit"),
        };
        // SAFETY: This is the unique live block from this buddy and request.
        unsafe { buddy.release(block) };
        drop(buddy);
    }
    assert_eq!(releases.get(), 1);

    let mut storage = AlignedStorage([const { MaybeUninit::uninit() }; 1024]);
    let source = CountingSource {
        inner: BufferSource::new(&mut storage.0),
        releases: &releases,
    };
    let buddy = match Buddy::try_new_in(
        source,
        Geometry::try_new(options(8), 1).expect("geometry"),
        Inline4K::new(),
    ) {
        Ok(buddy) => buddy,
        Err(_) => panic!("the caller buffer must fit"),
    };
    let _block = match buddy.try_allocate(request(16, 16).exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the block must fit"),
    };
    drop(buddy);
    assert_eq!(releases.get(), 1);
}

#[test]
fn inspect_reports_root_capacity_and_exact_live_block_count() {
    let mut storage = AlignedStorage([const { MaybeUninit::uninit() }; 1024]);
    let buddy = Buddy::try_new_in(
        BufferSource::new(&mut storage.0),
        Geometry::try_new(options(6), 1).expect("geometry"),
        Inline4K::new(),
    )
    .unwrap_or_else(|_| panic!("the caller buffer must fit"));
    let _block = buddy
        .try_allocate(request(16, 16).exact())
        .unwrap_or_else(|error| panic!("the block must fit: {error}"));
    let mut nodes = [None; 1];
    let mut counters = [None; 0];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    output.capture(&buddy);
    let stats = output
        .nodes()
        .first()
        .and_then(Option::as_ref)
        .map(|node| node.stats());
    assert_eq!(stats.map(|stats| stats.live_blocks()), Some(Some(1)));
    assert_eq!(stats.map(|stats| stats.live_requested_bytes()), Some(None));
    assert_eq!(stats.map(|stats| stats.retained_bytes()), Some(Some(1024)));
}

#[test]
fn passes_allocx_testkit_allocation_and_release_conformance() {
    let options = ConformanceOptions {
        seed: 0x00BA_DD1E,
        steps: 128,
        max_live_blocks: 8,
        max_request_size: 128,
        max_alignment: 256,
    };
    let mut runner = ConformanceRunner::new(BuddyFactory, options);
    let report = runner.run();
    assert_eq!(report.cases_run, report.cases_passed);
    assert!(report.failures.is_empty());
    assert!(report.skipped_cases.is_empty());
}

#[test]
fn bitmap_capacity_is_reserved_before_the_first_lease() {
    let error = match Buddy::try_new_in(
        FailingSource::new(SourceError::Exhausted),
        Geometry::try_new(options(8), 4).expect("geometry"),
        Inline::<4, 1, 5>::new(),
    ) {
        Ok(_) => panic!("sixteen leaves cannot fit in one byte"),
        Err(error) => error,
    };
    assert_eq!(error.alloc_error(), AllocError::metadata_exhausted());
    assert_eq!(error.into_parts().0.acquisitions.get(), 0);
}

#[cfg(feature = "inspect-ext")]
#[test]
fn detail_scans_maps_once_and_accounts_levels() {
    use allocx_buddy::diag::{FREE_BLOCKS, FREE_BYTES, LARGEST_BLOCK, MERGES, SPLITS};
    use allocx_core::diagnostics::{DiagnosticRequest, Reading};
    let mut storage = AlignedStorage([MaybeUninit::uninit(); 1024]);
    let buddy = Buddy::try_new_in(
        BufferSource::new(&mut storage.0),
        Geometry::try_new(options(8), 1).expect("geometry"),
        Inline4K::new(),
    )
    .expect("buddy");
    let small = request(9, 1);
    let mut p = buddy.try_allocate(small.exact()).expect("leaf");
    let before = p.pointer();
    let req = request(16, 16);
    // SAFETY: No live payload. Growing this leaf must not affect split,
    // merge or free-list metrics.
    unsafe { buddy.try_resize(&mut p, req.exact(), &[]) }.expect("same order");
    assert_eq!(p.pointer(), before);
    let mut grown = Some(p);
    for released in [false, true] {
        if released {
            // SAFETY: Single live block and its latest request.
            unsafe { buddy.release(grown.take().expect("live")) }
        }
        let defs = [LARGEST_BLOCK, FREE_BLOCKS, FREE_BYTES, SPLITS, MERGES];
        let mut nodes = [None];
        let mut detail = [None; 9];
        let mut o = InspectOutput::with_diagnostics(
            &mut nodes,
            &mut [],
            &mut detail,
            DiagnosticRequest::selected(&defs).with_scan_budget(100),
        )
        .expect("empty");
        o.capture(&buddy);
        let read = |def, index| {
            o.diagnostics()
                .iter()
                .flatten()
                .find(|r| r.def == def && r.index == index)
                .expect("field")
                .value
        };
        assert_eq!(
            read(&FREE_BYTES, None),
            Reading::Exact(if released { 256 } else { 240 })
        );
        assert_eq!(
            read(&LARGEST_BLOCK, None),
            Reading::Exact(if released { 256 } else { 128 })
        );
        for j in 4..=8 {
            assert_eq!(
                read(&FREE_BLOCKS, Some(j)),
                Reading::Exact(usize::from((j == 8) == released))
            );
        }
        #[cfg(feature = "diagnostic-events")]
        {
            assert_eq!(read(&SPLITS, None), Reading::Exact(4));
            assert_eq!(
                read(&MERGES, None),
                Reading::Exact(if released { 4 } else { 0 })
            );
        }
        #[cfg(not(feature = "diagnostic-events"))]
        {
            use allocx_core::diagnostics::Reason;
            for def in [&SPLITS, &MERGES] {
                assert_eq!(read(def, None), Reading::Unavailable(Reason::Disabled));
            }
        }
        assert_eq!(o.diagnostic_report().expect("enabled").scan_used, 9);
    }
}
