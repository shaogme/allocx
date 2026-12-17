use core::alloc::Layout;
use std::{
    cell::Cell,
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
};

use allocx_box::{Box, BoxAllocError};
use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, BlockGuard, LiveBlock, Release, ReserveError,
};
use allocx_testkit::{InspectStatsExt, ModelAllocator, ModelConfig};

struct DropCount(Rc<Cell<usize>>);

impl Drop for DropCount {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

#[repr(align(64))]
#[derive(Clone)]
struct Aligned(u64);

fn make_allocator(region_bytes: usize) -> ModelAllocator {
    match ModelAllocator::new(ModelConfig {
        region_bytes,
        max_alignment: 128,
        max_metadata_records: 8,
    }) {
        Ok(allocator) => allocator,
        Err(_) => panic!("the test allocator must be created"),
    }
}

#[test]
fn allocation_alignment_clone_and_into_inner_release_their_exact_blocks() {
    let allocator = make_allocator(512);
    let drops = Rc::new(Cell::new(0));
    let mut value = Box::try_new_in(Aligned(41), &allocator)
        .unwrap_or_else(|_| panic!("the aligned value must fit"));
    assert_eq!(value.0, 41);
    assert_eq!(value.get() as *const Aligned as usize % 64, 0);
    value.0 = 42;

    let clone_allocator = make_allocator(512);
    let clone = value
        .try_clone_in(&clone_allocator)
        .unwrap_or_else(|_| panic!("the clone must fit"));
    assert_eq!(clone.0, 42);
    assert_eq!(clone_allocator.inspect_stats().live_blocks(), Some(1));
    drop(clone);
    assert_eq!(clone_allocator.inspect_stats().live_blocks(), Some(0));

    let owned = Box::try_new_in(DropCount(Rc::clone(&drops)), &allocator)
        .unwrap_or_else(|_| panic!("the drop probe must fit"));
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(2));
    let owned = owned.into_inner();
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    assert_eq!(drops.get(), 0);
    drop(owned);
    assert_eq!(drops.get(), 1);

    drop(value);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

static ZERO_SIZED_DROPS: AtomicUsize = AtomicUsize::new(0);

struct ZeroSizedDrop;

impl Drop for ZeroSizedDrop {
    fn drop(&mut self) {
        ZERO_SIZED_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn zero_sized_box_drops_its_logical_value_without_allocating() {
    let allocator = make_allocator(64);
    ZERO_SIZED_DROPS.store(0, Ordering::SeqCst);
    let value = Box::try_new_in(ZeroSizedDrop, &allocator)
        .unwrap_or_else(|_| panic!("a zero-sized value must not allocate"));
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
    drop(value);
    assert_eq!(ZERO_SIZED_DROPS.load(Ordering::SeqCst), 1);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn allocation_failure_returns_the_value_and_allocator_handle() {
    let allocator = make_allocator(16);
    let layout = Layout::new::<[u8; 16]>();
    let request = match AllocRequest::try_new(layout) {
        Ok(request) => request,
        Err(_) => panic!("the test request must be valid"),
    };
    let blocker = match allocator.try_allocate(request.exact()) {
        Ok(blocker) => blocker,
        Err(_) => panic!("the blocker must consume the allocator region"),
    };
    let error: BoxAllocError<[u8; 16], _> = match Box::try_new_in([7; 16], allocator) {
        Ok(_) => panic!("the occupied allocator region must reject the value"),
        Err(error) => error,
    };
    assert_eq!(error.error(), ReserveError::Alloc(AllocError::exhausted()));
    let parts = error.into_parts();
    assert_eq!(parts.value, [7; 16]);
    assert_eq!(parts.allocator.inspect_stats().live_blocks(), Some(1));
    // SAFETY: `blocker` is still the unique live block associated with this exact request.
    unsafe { parts.allocator.release(blocker) };
    assert_eq!(parts.allocator.inspect_stats().live_blocks(), Some(0));
}

struct PanicsOnDrop {
    _byte: u8,
}

impl Drop for PanicsOnDrop {
    fn drop(&mut self) {
        panic!("expected destructor panic");
    }
}

#[test]
fn destructor_panic_still_releases_the_box_block() {
    let allocator = make_allocator(128);
    let value = Box::try_new_in(PanicsOnDrop { _byte: 0 }, &allocator)
        .unwrap_or_else(|_| panic!("the panic probe must fit"));
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    let result = catch_unwind(AssertUnwindSafe(|| drop(value)));
    assert!(result.is_err());
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn shared_block_guard_releases_or_transfers_exactly_one_block() {
    let allocator = make_allocator(128);
    let request = match AllocRequest::try_new(Layout::new::<u64>()) {
        Ok(request) => request,
        Err(_) => panic!("the block request must be valid"),
    };
    let guard = match BlockGuard::try_new(&allocator, request) {
        Ok(guard) => guard,
        Err(_) => panic!("the block must fit"),
    };
    assert_eq!(guard.request(), request);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    drop(guard);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));

    let guard = match BlockGuard::try_new(&allocator, request) {
        Ok(guard) => guard,
        Err(_) => panic!("the block must fit again"),
    };
    let (_, pointer) = guard.into_raw_parts();
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    // SAFETY: `into_raw_parts` transferred the unique block and its exact request to this test.
    unsafe { allocator.release(pointer) };
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

struct ClonePanic<'a>(&'a Cell<usize>);

impl Clone for ClonePanic<'_> {
    fn clone(&self) -> Self {
        self.0.set(self.0.get() + 1);
        panic!("clone failed")
    }
}

#[test]
fn clone_reserves_before_user_code_and_releases_on_unwind() {
    let calls = Cell::new(0);
    let source = make_allocator(128);
    let target = make_allocator(128);
    let item = Box::try_new_in(ClonePanic(&calls), &source).unwrap_or_else(|_| panic!("source"));
    let blocker = Box::try_new_in([0u8; 128], &target).unwrap_or_else(|_| panic!("blocker"));
    assert!(item.try_clone_in(&target).is_err());
    assert_eq!(calls.get(), 0);
    drop(blocker);
    assert!(catch_unwind(AssertUnwindSafe(|| item.try_clone_in(&target))).is_err());
    assert_eq!(item.0.get(), 1);
    assert_eq!(target.inspect_stats().live_blocks(), Some(0));
    assert_eq!(source.inspect_stats().live_blocks(), Some(1));
}

struct PanicHandle<'a>(&'a ModelAllocator);

impl Drop for PanicHandle<'_> {
    fn drop(&mut self) {
        panic!("handle drop")
    }
}

// SAFETY: forwards to one stable, borrowed model endpoint.
unsafe impl Allocate for PanicHandle<'_> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.0.try_allocate(goal)
    }
}

// SAFETY: release itself is distinct from dropping the handle.
unsafe impl Release for PanicHandle<'_> {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: forwards the exact allocation and unique return right.
        unsafe { self.0.release(current) };
    }
}

#[test]
fn handle_drop_panic_drops_extracted_local_exactly_once() {
    let allocator = make_allocator(128);
    let drops = Rc::new(Cell::new(0));
    let item = Box::try_new_in(DropCount(Rc::clone(&drops)), PanicHandle(&allocator))
        .unwrap_or_else(|_| panic!("fits"));
    assert!(catch_unwind(AssertUnwindSafe(|| item.into_inner())).is_err());
    assert_eq!(drops.get(), 1);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}
