use core::ptr::{self, NonNull};

use std::{
    cell::{Cell, RefCell},
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc as StdRc,
    sync::atomic::{AtomicUsize, Ordering},
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, RefCountError, Release, ReserveError, TryClone,
};
use allocx_rc::{CyclicError, MakeMutError, Rc, Weak};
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

#[test]
fn cyclic_errors_recover_only_uncommitted_inputs_and_never_revive_weak_handles() {
    let exhausted = make_allocator(1024, 0);
    let allocator = make_allocator(1024, 2);
    let called = Cell::new(false);
    let attempt = Rc::try_new_cyclic_in(
        |_| {
            called.set(true);
            Ok::<_, ()>(17)
        },
        &exhausted,
    );
    let Err(CyclicError::Allocate(error)) = attempt else {
        panic!("reserve must fail");
    };
    let parts = error.into_parts();
    assert_eq!(
        parts.error,
        ReserveError::Alloc(AllocError::metadata_exhausted())
    );
    assert!(ptr::eq(parts.allocator, &exhausted));
    assert!(!called.get());
    let owner = Rc::try_new_cyclic_in(parts.value, &allocator).expect("retry initializer");
    assert!(called.get());
    assert_eq!(*owner, 17);
    drop(owner);

    let result = Rc::<PanicsOnDrop, _>::try_new_cyclic_in(
        |ticket| Err(ticket.try_clone().expect("escape in error")),
        &allocator,
    );
    let Err(CyclicError::Init(weak)) = result else {
        panic!("initializer should have failed");
    };
    assert_eq!((weak.strong_count(), weak.weak_count()), (0, 1));
    assert!(matches!(weak.try_upgrade(), Ok(None)));
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    drop(weak);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));

    let mut escaped = None;
    let panic = catch_unwind(AssertUnwindSafe(|| {
        let _ = Rc::<PanicsOnDrop, _>::try_new_cyclic_in::<_, ()>(
            |ticket| {
                escaped = Some(ticket.try_clone().expect("escape before panic"));
                panic!("initializer");
            },
            &allocator,
        );
    }));
    assert!(panic.is_err());
    let weak = escaped.expect("escaped");
    assert_eq!((weak.strong_count(), weak.weak_count()), (0, 1));
    assert!(matches!(weak.try_upgrade(), Ok(None)));
    drop(weak);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn cyclic_self_reference_stays_on_the_original_block_after_a_move() {
    #[repr(align(256))]
    struct Node<'a> {
        parent: Weak<Self, &'a ModelAllocator>,
        value: usize,
    }
    impl TryClone for Node<'_> {
        type Error = ();

        fn try_clone(&self) -> Result<Self, Self::Error> {
            Err(())
        }
    }

    let allocator = make_allocator(4096, 2);
    let mut owner = Rc::try_new_cyclic_in(
        |ticket| {
            assert_eq!((ticket.strong_count(), ticket.weak_count()), (0, 1));
            assert!(matches!(ticket.try_upgrade(), Ok(None)));
            Ok::<_, RefCountError>(Node {
                parent: ticket.try_clone()?,
                value: 7,
            })
        },
        &allocator,
    )
    .expect("initialize");
    assert_eq!((Rc::strong_count(&owner), Rc::weak_count(&owner)), (1, 1));
    assert_eq!(
        owner
            .parent
            .try_upgrade()
            .expect("count")
            .expect("live")
            .value,
        7
    );
    Rc::try_make_mut(&mut owner)
        .expect("move rather than copy")
        .value = 9;
    assert_eq!(owner.value, 9);
    assert!(matches!(owner.parent.try_upgrade(), Ok(None)));
    assert_eq!(Rc::weak_count(&owner), 0);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(2));
    drop(owner);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[derive(Debug, PartialEq)]
struct Value(Option<u8>);

impl TryClone for Value {
    type Error = u8;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        fn copy(n: u8) -> Value {
            assert_ne!(n, 0, "clone panic");
            Value(Some(n))
        }
        self.0.ok_or(13).map(copy)
    }
}

#[test]
fn cow_separates_domains_and_cleans_up_unpublished_copies_on_error_or_panic() {
    let source = make_allocator(1024, 1);
    let target = make_allocator(1024, 1);
    for n in [None, Some(0), Some(1)] {
        let mut owner = Rc::try_new_in(Value(n), &source).unwrap_or_else(|_| panic!("construct"));
        // Only one record: a unique owner must not try to reserve another block.
        Rc::try_make_mut(&mut owner).expect("in place");
        let peer = owner.try_clone().expect("keep old owner");
        let weak = owner.try_downgrade().expect("observer");
        assert_eq!(
            Rc::try_make_mut(&mut owner),
            Err(MakeMutError::Reserve(ReserveError::Alloc(
                AllocError::metadata_exhausted()
            )))
        );
        let result = catch_unwind(AssertUnwindSafe(|| {
            Rc::try_make_mut_in(&mut owner, &target).map(|value| value.0 = Some(88))
        }));
        match n {
            None => assert_eq!(result.expect("error"), Err(MakeMutError::Payload(13))),
            Some(0) => assert!(result.is_err()),
            Some(_) => assert_eq!(result.expect("copy"), Ok(())),
        }
        if n == Some(1) {
            assert_eq!(owner.0, Some(88));
            assert_eq!(target.inspect_stats().live_blocks(), Some(1));
        } else {
            assert!(ptr::eq(owner.get(), peer.get()));
            assert_eq!(target.inspect_stats().live_blocks(), Some(0));
        }
        assert_eq!(peer.0, n);
        assert_eq!(weak.try_upgrade().expect("count").expect("live").0, n);
        drop(owner);
        drop(peer);
        drop(weak);
        assert_eq!(source.inspect_stats().live_blocks(), Some(0));
        assert_eq!(target.inspect_stats().live_blocks(), Some(0));
    }
}

// A callback may reenter the original control block while a target is reserved.
struct Reentrant {
    inner: StdRc<ModelAllocator>,
    before: Option<Box<dyn Fn()>>,
    panic_on_drop: bool,
}

impl Clone for Reentrant {
    fn clone(&self) -> Self {
        panic!("unique owners must not clone the handle")
    }
}

impl Drop for Reentrant {
    fn drop(&mut self) {
        assert!(!self.panic_on_drop, "original allocator dropped");
    }
}

// SAFETY: The callback runs before requesting any storage. Successful requests
// are forwarded unchanged to the model, which owns the allocation domain.
unsafe impl Allocate for Reentrant {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        if let Some(callback) = &self.before {
            callback();
        }
        self.inner.try_allocate(request)
    }
}

// SAFETY: The original exact layout and pointer go to the same model domain.
unsafe impl Release for Reentrant {
    unsafe fn release(&self, ptr: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller guarantees unique access to the exact live block.
        unsafe { self.inner.release(ptr, request) };
    }
}

#[test]
fn cow_rechecks_after_a_reentrant_allocator_upgrades_the_old_weak() {
    let inner = StdRc::new(make_allocator(1024, 2));
    let source = Reentrant {
        inner: inner.clone(),
        before: None,
        panic_on_drop: false,
    };
    let mut owner = Rc::try_new_in(Value(Some(2)), source).unwrap_or_else(|_| panic!("construct"));
    Rc::try_make_mut(&mut owner).expect("does not clone allocator");
    let weak = owner.try_downgrade().expect("downgrade");
    let competing = StdRc::new(RefCell::new(None));
    let captured = competing.clone();
    let target = Reentrant {
        inner: inner.clone(),
        before: Some(Box::new(move || {
            *captured.borrow_mut() = weak.try_upgrade().expect("upgrade");
        })),
        panic_on_drop: false,
    };
    Rc::try_make_mut_in(&mut owner, target)
        .expect("copy after reentry")
        .0 = Some(9);
    let peer = competing.borrow_mut().take().expect("reentrant owner");
    assert_eq!((peer.0, owner.0), (Some(2), Some(9)));
    drop((peer, owner));
    assert_eq!(inner.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn cow_installs_the_new_owner_before_an_old_allocator_can_panic() {
    let inner = StdRc::new(make_allocator(1024, 2));
    let source = Reentrant {
        inner: inner.clone(),
        before: None,
        panic_on_drop: true,
    };
    let mut owner = Rc::try_new_in(Value(None), source).unwrap_or_else(|_| panic!("construct"));
    let weak = RefCell::new(Some(owner.try_downgrade().expect("downgrade")));
    let target = Reentrant {
        inner: inner.clone(),
        before: Some(Box::new(move || drop(weak.take()))),
        panic_on_drop: false,
    };
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _ = Rc::try_make_mut_in(&mut owner, target);
    }));
    assert!(result.is_err());
    assert_eq!(owner.0, None);
    assert_eq!(Rc::strong_count(&owner), 1);
    assert_eq!(inner.inspect_stats().live_blocks(), Some(1));
    drop(owner);
    assert_eq!(inner.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn cow_copy_commits_before_the_original_payload_panics_while_dropping() {
    struct Payload<'a> {
        peer: RefCell<Option<Rc<Self, &'a ModelAllocator>>>,
        original: bool,
    }
    impl TryClone for Payload<'_> {
        type Error = ();

        fn try_clone(&self) -> Result<Self, Self::Error> {
            drop(self.peer.take());
            Ok(Self {
                peer: RefCell::new(None),
                original: false,
            })
        }
    }
    impl Drop for Payload<'_> {
        fn drop(&mut self) {
            assert!(!self.original, "original payload dropped");
        }
    }
    let allocator = make_allocator(1024, 2);
    let mut owner = Rc::try_new_in(
        Payload {
            peer: RefCell::new(None),
            original: true,
        },
        &allocator,
    )
    .unwrap_or_else(|_| panic!("construct"));
    *owner.peer.borrow_mut() = Some(owner.try_clone().expect("retain"));
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _ = Rc::try_make_mut(&mut owner);
    }));
    assert!(result.is_err());
    assert!(!owner.original);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    drop(owner);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}
