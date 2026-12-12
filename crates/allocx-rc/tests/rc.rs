use core::ptr::{self, NonNull};

use std::{
    cell::Cell,
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc as StdRc,
    sync::atomic::{AtomicUsize, Ordering},
};

use allocx_core::{AllocError, AllocRequest, Allocate, Release, ReserveError};
use allocx_rc::{Rc, Weak};
use allocx_testkit::{InspectStatsExt, ModelAllocator, ModelConfig};

struct CountingAllocator<'a> {
    inner: &'a ModelAllocator,
    drops: StdRc<Cell<usize>>,
}

impl Drop for CountingAllocator<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

// SAFETY: Allocation requests are forwarded unchanged to the model allocator.
unsafe impl Allocate for CountingAllocator<'_> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.inner.try_allocate(request)
    }
}

// SAFETY: Every block is released once in the same wrapped allocation domain.
unsafe impl Release for CountingAllocator<'_> {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller's exact block and ownership guarantees apply to the wrapped allocator.
        unsafe { self.inner.release(ptr, request) };
    }
}

struct DropCount(StdRc<Cell<usize>>);

impl Drop for DropCount {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

struct WeakDropProbe<'a> {
    weak_pointer: &'a Cell<*const ()>,
}

impl<'a> Drop for WeakDropProbe<'a> {
    fn drop(&mut self) {
        let pointer = self.weak_pointer.get();
        assert!(!pointer.is_null());
        // SAFETY: The test sets this pointer from its live weak handle and drops the strong owner
        // before that weak handle, so the handle remains valid while this payload is destroyed.
        let weak = unsafe { &*pointer.cast::<Weak<WeakDropProbe<'a>, &'a ModelAllocator>>() };
        assert_eq!(weak.strong_count(), 0);
        assert!(matches!(weak.try_upgrade(), Ok(None)));
    }
}

struct PanicsOnDrop;

impl Drop for PanicsOnDrop {
    fn drop(&mut self) {
        panic!("expected destructor panic");
    }
}

#[repr(align(256))]
struct OverAligned(u8);

static ZERO_SIZED_DROPS: AtomicUsize = AtomicUsize::new(0);

struct ZeroSizedDrop;

impl Drop for ZeroSizedDrop {
    fn drop(&mut self) {
        ZERO_SIZED_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

fn make_allocator(region_bytes: usize, max_metadata_records: usize) -> ModelAllocator {
    match ModelAllocator::new(ModelConfig {
        region_bytes,
        max_alignment: 512,
        max_metadata_records,
    }) {
        Ok(allocator) => allocator,
        Err(_) => panic!("the model allocator configuration must be valid"),
    }
}

#[test]
fn single_thread_model_confirms_control_block_lifetime_transitions() {
    let allocator = make_allocator(1024, 8);
    let drops = StdRc::new(Cell::new(0));
    let allocator_drops = StdRc::new(Cell::new(0));
    let allocator_handle = CountingAllocator {
        inner: &allocator,
        drops: StdRc::clone(&allocator_drops),
    };
    let owner = Rc::try_new_in(DropCount(StdRc::clone(&drops)), allocator_handle)
        .unwrap_or_else(|_| panic!("the payload must fit"));
    let weak = owner
        .try_downgrade()
        .unwrap_or_else(|_| panic!("the weak count must fit"));
    let clone = owner
        .try_clone()
        .unwrap_or_else(|_| panic!("the strong count must fit"));

    assert_eq!(Rc::strong_count(&owner), 2);
    assert_eq!(Rc::weak_count(&owner), 1);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    drop(clone);
    assert_eq!(Rc::strong_count(&owner), 1);

    drop(owner);
    assert_eq!(drops.get(), 1);
    assert_eq!(weak.strong_count(), 0);
    assert_eq!(weak.weak_count(), 1);
    assert!(weak.try_upgrade().is_ok_and(|owner| owner.is_none()));
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    assert_eq!(allocator_drops.get(), 0);

    drop(weak);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
    assert_eq!(allocator_drops.get(), 1);
}

#[test]
fn weak_queries_during_payload_drop_only_access_reference_counts() {
    let allocator = make_allocator(1024, 8);
    let weak_pointer = Cell::new(ptr::null());
    let owner = Rc::try_new_in(
        WeakDropProbe {
            weak_pointer: &weak_pointer,
        },
        &allocator,
    )
    .unwrap_or_else(|_| panic!("the payload must fit"));
    let weak = owner
        .try_downgrade()
        .unwrap_or_else(|_| panic!("the weak count must fit"));
    weak_pointer.set(ptr::from_ref(&weak).cast());

    drop(owner);

    drop(weak);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn try_unwrap_transfers_payload_and_leaves_explicit_weak_storage_alive() {
    let allocator = make_allocator(1024, 8);
    let drops = StdRc::new(Cell::new(0));
    let owner = Rc::try_new_in(DropCount(StdRc::clone(&drops)), &allocator)
        .unwrap_or_else(|_| panic!("the payload must fit"));
    let weak = owner
        .try_downgrade()
        .unwrap_or_else(|_| panic!("the weak count must fit"));
    let clone = owner
        .try_clone()
        .unwrap_or_else(|_| panic!("the strong count must fit"));

    let owner = match Rc::try_unwrap(owner) {
        Ok(_) => panic!("multiple strong owners must prevent unwrapping"),
        Err(owner) => owner,
    };
    assert_eq!(Rc::strong_count(&owner), 2);
    drop(clone);

    let value =
        Rc::try_unwrap(owner).unwrap_or_else(|_| panic!("the sole strong owner must unwrap"));
    assert_eq!(drops.get(), 0);
    assert_eq!(weak.strong_count(), 0);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    drop(value);
    assert_eq!(drops.get(), 1);
    drop(weak);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn over_aligned_and_zero_sized_payloads_use_the_control_block_lifetime() {
    let allocator = make_allocator(1024, 8);
    let aligned = Rc::try_new_in(OverAligned(41), &allocator)
        .unwrap_or_else(|_| panic!("the aligned payload must fit"));
    assert_eq!(aligned.0, 41);
    assert_eq!((&*aligned as *const OverAligned as usize) % 256, 0);
    drop(aligned);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));

    ZERO_SIZED_DROPS.store(0, Ordering::SeqCst);
    let owner = Rc::try_new_in(ZeroSizedDrop, &allocator)
        .unwrap_or_else(|_| panic!("the zero-sized payload control block must fit"));
    let weak = owner
        .try_downgrade()
        .unwrap_or_else(|_| panic!("the weak count must fit"));
    drop(owner);
    assert_eq!(ZERO_SIZED_DROPS.load(Ordering::SeqCst), 1);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    drop(weak);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn failed_construction_returns_value_and_allocator() {
    let allocator = make_allocator(1024, 0);
    let drops = StdRc::new(Cell::new(0));
    let allocator_drops = StdRc::new(Cell::new(0));
    let allocator_handle = CountingAllocator {
        inner: &allocator,
        drops: StdRc::clone(&allocator_drops),
    };
    let error = match Rc::try_new_in(DropCount(StdRc::clone(&drops)), allocator_handle) {
        Ok(_) => panic!("the empty metadata table must reject allocation"),
        Err(error) => error,
    };
    assert_eq!(
        error.error(),
        ReserveError::Alloc(AllocError::metadata_exhausted())
    );
    let parts = error.into_parts();
    assert_eq!(parts.allocator.inner.inspect_stats().live_blocks(), Some(0));
    drop(parts.value);
    assert_eq!(drops.get(), 1);
    assert_eq!(allocator_drops.get(), 0);
    drop(parts.allocator);
    assert_eq!(allocator_drops.get(), 1);
}

#[test]
fn payload_drop_panic_still_retires_the_implicit_weak_once() {
    let allocator = make_allocator(1024, 8);
    let owner = Rc::try_new_in(PanicsOnDrop, &allocator)
        .unwrap_or_else(|_| panic!("the panic probe must fit"));
    let weak = owner
        .try_downgrade()
        .unwrap_or_else(|_| panic!("the weak count must fit"));

    let result = catch_unwind(AssertUnwindSafe(|| drop(owner)));
    assert!(result.is_err());
    assert_eq!(weak.strong_count(), 0);
    assert!(weak.try_upgrade().is_ok_and(|owner| owner.is_none()));
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    drop(weak);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn payload_drop_panic_without_explicit_weak_releases_the_control_block() {
    let allocator = make_allocator(1024, 8);
    let allocator_drops = StdRc::new(Cell::new(0));
    let allocator_handle = CountingAllocator {
        inner: &allocator,
        drops: StdRc::clone(&allocator_drops),
    };
    let owner = Rc::try_new_in(PanicsOnDrop, allocator_handle)
        .unwrap_or_else(|_| panic!("the panic probe must fit"));

    let result = catch_unwind(AssertUnwindSafe(|| drop(owner)));
    assert!(result.is_err());
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
    assert_eq!(allocator_drops.get(), 1);
}

#[cfg(feature = "panic-api")]
#[test]
fn panic_api_clones_and_upgrades_without_cloning_the_payload() {
    let allocator = make_allocator(1024, 8);
    let owner =
        Rc::try_new_in(17_u64, &allocator).unwrap_or_else(|_| panic!("the payload must fit"));
    let clone = owner.clone();
    let weak = Rc::downgrade(&owner);
    let weak_clone = weak.clone();

    assert_eq!(Rc::strong_count(&owner), 2);
    assert_eq!(Rc::weak_count(&owner), 2);
    let upgraded = weak
        .upgrade()
        .unwrap_or_else(|| panic!("the owner is live"));
    assert_eq!(*upgraded, 17);
    drop(upgraded);
    drop(weak_clone);
    drop(weak);
    drop(clone);
    drop(owner);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}
