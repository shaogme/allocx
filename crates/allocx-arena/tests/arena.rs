use core::{
    alloc::Layout,
    cell::Cell,
    mem::{MaybeUninit, align_of, size_of},
};

use allocx_arena::{Arena, ArenaResetError};
use allocx_buffer::BufferSource;
use allocx_core::{
    AllocError, AllocErrorKind, AllocRequest, Allocate, BackendDomain, InspectOutput, Release,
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
    let mut arena = match Arena::try_new_in(BufferSource::new(bytes), request(256, 1)) {
        Ok(arena) => arena,
        Err(_) => panic!("the extent must fit"),
    };
    let block_request = request(8, 64);
    let pointer = match arena.try_allocate(block_request) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the aligned block must fit"),
    };
    assert_eq!(pointer.as_ptr().align_offset(64), 0);
    assert!(arena.used() >= 8);
    assert_eq!(
        arena.try_reset(),
        Err(ArenaResetError::OutstandingAllocations)
    );

    let used = arena.used();
    assert_eq!(
        arena.try_allocate(request(500, 1)),
        Err(AllocError::exhausted())
    );
    assert_eq!(arena.used(), used);
    // SAFETY: The pointer is the unique block just returned for this exact request.
    unsafe { arena.release(pointer, block_request) };
    assert_eq!(arena.used(), used);
    assert_eq!(arena.try_reset(), Ok(()));
    assert_eq!(arena.used(), 0);
}

#[test]
fn failed_initialization_returns_its_source_for_retry() {
    let mut storage: [MaybeUninit<u8>; 0] = [];
    let error = match Arena::try_new_in(BufferSource::new(&mut storage), request(1, 1)) {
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
    let domain = BackendDomain::POSIX_ERRNO;
    let source_error = SourceError::Backend { domain, code: -19 };
    let error = match Arena::try_new_in(
        FailingSource {
            error: source_error,
        },
        request(8, 8),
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
    let mut arena = match Arena::try_new_in(BufferSource::new(&mut storage), request(128, 1)) {
        Ok(arena) => arena,
        Err(_) => panic!("the extent must fit"),
    };
    let _pointer = match arena.try_allocate(request(16, 8)) {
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
        let arena = match Arena::try_new_in(source, request(128, 1)) {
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
    let arena = match Arena::try_new_in(source, request(128, 1)) {
        Ok(arena) => arena,
        Err(_) => panic!("the extent must fit"),
    };
    let _pointer = match arena.try_allocate(request(8, 8)) {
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
    let mut arena = match Arena::try_new_in(BufferSource::new(&mut storage), request(128, 1)) {
        Ok(arena) => arena,
        Err(_) => panic!("the extent must fit"),
    };
    let drops = Cell::new(0);
    let block_request = request(size_of::<DropMark<'_>>(), align_of::<DropMark<'_>>());
    let pointer = match arena.try_allocate(block_request) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the block must fit"),
    };
    // SAFETY: The block has the exact size and alignment of DropMark and has one raw owner.
    unsafe {
        pointer
            .cast::<DropMark<'_>>()
            .as_ptr()
            .write(DropMark { drops: &drops })
    };
    // SAFETY: The raw block is uniquely owned; intentionally skipping Drop is equivalent to
    // forgetting the value before ending its byte allocation.
    unsafe { arena.release(pointer, block_request) };
    assert_eq!(arena.try_reset(), Ok(()));
    assert_eq!(drops.get(), 0);
}

#[test]
fn inspect_reports_live_blocks_and_retained_capacity_without_estimating_requests() {
    let mut storage = [const { MaybeUninit::uninit() }; 64];
    let arena = Arena::try_new_in(BufferSource::new(&mut storage), request(64, 1))
        .unwrap_or_else(|_| panic!("the extent must fit"));
    let _pointer = arena
        .try_allocate(request(8, 8))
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
