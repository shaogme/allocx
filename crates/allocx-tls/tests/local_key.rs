use std::{
    alloc::{alloc, dealloc},
    cell::Cell,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::NonNull,
    sync::{
        Arc, Barrier,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};

use allocx_core::{AllocError, AllocGoal, Allocate, LiveBlock, Release};
use allocx_tls::{LocalKey, TlsError};

#[cfg(target_os = "windows")]
use allocx_tls::{StaticBinding, StaticBindingKey};
#[cfg(target_os = "windows")]
use core::{
    ffi::c_void,
    ptr::{eq, null_mut},
    sync::atomic::AtomicPtr,
};

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn ConvertFiberToThread() -> i32;
    fn ConvertThreadToFiber(parameter: *mut c_void) -> *mut c_void;
    fn CreateFiber(
        stack_size: usize,
        start_address: unsafe extern "system" fn(*mut c_void),
        parameter: *mut c_void,
    ) -> *mut c_void;
    fn DeleteFiber(fiber: *mut c_void);
    fn SwitchToFiber(fiber: *mut c_void);
}

struct TestAllocator {
    fail: AtomicBool,
    allocations: AtomicUsize,
    releases: AtomicUsize,
}

impl TestAllocator {
    const fn new() -> Self {
        Self {
            fail: AtomicBool::new(false),
            allocations: AtomicUsize::new(0),
            releases: AtomicUsize::new(0),
        }
    }
}

unsafe impl Allocate for TestAllocator {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        if self.fail.load(Ordering::Relaxed) {
            return Err(AllocError::exhausted());
        }
        // SAFETY: The test allocator delegates this valid request to the system allocator.
        let pointer = unsafe { alloc(*request.layout()) };
        let Some(pointer) = NonNull::new(pointer) else {
            return Err(AllocError::exhausted());
        };
        self.allocations.fetch_add(1, Ordering::Relaxed);
        {
            // SAFETY: The fresh disjoint allocation meets the exact layout.
            Ok(unsafe { LiveBlock::issue(pointer, goal, goal.request().layout().size()) })
        }
    }
}

unsafe impl Release for TestAllocator {
    unsafe fn release(&self, current: LiveBlock) {
        let request = current.request();
        let pointer = current.pointer();

        // SAFETY: Each test passes the exact pointer and request previously allocated here.
        unsafe { dealloc(pointer.as_ptr(), *request.layout()) };
        self.releases.fetch_add(1, Ordering::Relaxed);
    }
}

struct DropProbe(&'static AtomicUsize);

#[cfg(target_os = "windows")]
struct FiberDropProbe {
    drops: &'static AtomicUsize,
    marker: usize,
}

#[cfg(target_os = "windows")]
struct StaticFiberProbe(AtomicUsize);

#[cfg(target_os = "windows")]
impl StaticBinding for StaticFiberProbe {
    fn on_exit(&'static self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[cfg(target_os = "windows")]
struct FiberThreadGuard;

#[cfg(target_os = "windows")]
struct FiberMigrationResult {
    scheduled: bool,
    resumed_with_state: bool,
    parent_preserved: bool,
}

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

static THREAD_ALLOCATOR: TestAllocator = TestAllocator::new();
static THREAD_KEY: LocalKey<usize, TestAllocator> = LocalKey::new(&THREAD_ALLOCATOR);
static DROP_ALLOCATOR: TestAllocator = TestAllocator::new();
static DROPS: AtomicUsize = AtomicUsize::new(0);
static DROP_KEY: LocalKey<DropProbe, TestAllocator> = LocalKey::new(&DROP_ALLOCATOR);
static RETRY_ALLOCATOR: TestAllocator = TestAllocator::new();
static RETRY_KEY: LocalKey<usize, TestAllocator> = LocalKey::new(&RETRY_ALLOCATOR);
static FAIL_ALLOCATOR: TestAllocator = TestAllocator::new();
static FAIL_KEY: LocalKey<usize, TestAllocator> = LocalKey::new(&FAIL_ALLOCATOR);
#[cfg(target_os = "windows")]
static FIBER_ALLOCATOR: TestAllocator = TestAllocator::new();
#[cfg(target_os = "windows")]
static FIBER_DROPS: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_os = "windows")]
static PARENT_FIBER_DROPS: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_os = "windows")]
static FIBER_INITIALIZED: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "windows")]
static FIBER_RESUMED_WITH_STATE: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "windows")]
static FIBER_RESUME_TARGET: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
#[cfg(target_os = "windows")]
static FIBER_KEY: LocalKey<FiberDropProbe, TestAllocator> = LocalKey::new(&FIBER_ALLOCATOR);
#[cfg(target_os = "windows")]
static STATIC_FLS: StaticBindingKey<StaticFiberProbe> = StaticBindingKey::new();
#[cfg(target_os = "windows")]
static CHILD: StaticFiberProbe = StaticFiberProbe(AtomicUsize::new(0));
#[cfg(target_os = "windows")]
static PARENT: StaticFiberProbe = StaticFiberProbe(AtomicUsize::new(0));

#[cfg(target_os = "windows")]
impl Drop for FiberDropProbe {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(target_os = "windows")]
impl Drop for FiberThreadGuard {
    fn drop(&mut self) {
        // SAFETY: This guard is dropped on the fiber that converted the current thread.
        unsafe { ConvertFiberToThread() };
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn initialize_fiber(parent: *mut c_void) {
    let initialized = FIBER_KEY.try_with_or_init(
        || FiberDropProbe {
            drops: &FIBER_DROPS,
            marker: 0xA110,
        },
        |value| value.marker == 0xA110,
    );
    let static_bound = STATIC_FLS.bind(&CHILD).is_ok();
    FIBER_INITIALIZED.store(initialized == Ok(true) && static_bound, Ordering::Release);
    // SAFETY: The callback receives the live parent fiber created by this test.
    unsafe { SwitchToFiber(parent) };
    let resumed = FIBER_KEY
        .try_with(|value| value.marker == 0xA110)
        .unwrap_or(false);
    let static_resumed = matches!(STATIC_FLS.current(), Ok(Some(value)) if eq(value, &CHILD));
    FIBER_RESUMED_WITH_STATE.store(resumed && static_resumed, Ordering::Release);
    let destination = FIBER_RESUME_TARGET.load(Ordering::Acquire);
    // SAFETY: The receiving thread publishes its converted parent fiber before resuming this one.
    unsafe { SwitchToFiber(destination) };
}

#[test]
fn tls_contexts_are_isolated_and_state_is_released_on_thread_exit() {
    let barrier = Arc::new(Barrier::new(3));
    let first_barrier = Arc::clone(&barrier);
    let first = thread::spawn(move || {
        first_barrier.wait();
        THREAD_KEY
            .try_with_or_init(|| 17, |value| *value)
            .unwrap_or_default()
    });
    let second_barrier = Arc::clone(&barrier);
    let second = thread::spawn(move || {
        second_barrier.wait();
        THREAD_KEY
            .try_with_or_init(|| 29, |value| *value)
            .unwrap_or_default()
    });

    barrier.wait();
    assert_eq!(first.join().ok(), Some(17));
    assert_eq!(second.join().ok(), Some(29));
    assert_eq!(THREAD_ALLOCATOR.allocations.load(Ordering::Relaxed), 2);
    assert_eq!(THREAD_ALLOCATOR.releases.load(Ordering::Relaxed), 2);
}

#[test]
fn tls_destructor_drops_the_value_before_releasing_its_storage() {
    DROPS.store(0, Ordering::Relaxed);
    let thread = thread::spawn(|| {
        DROP_KEY
            .try_with_or_init(|| DropProbe(&DROPS), |_| ())
            .is_ok()
    });

    assert_eq!(thread.join().ok(), Some(true));
    assert_eq!(DROPS.load(Ordering::Relaxed), 1);
    assert_eq!(DROP_ALLOCATOR.allocations.load(Ordering::Relaxed), 1);
    assert_eq!(DROP_ALLOCATOR.releases.load(Ordering::Relaxed), 1);
}

#[test]
fn initialization_is_fallible_reentrant_and_recoverable_after_panic() {
    let missing = RETRY_KEY.try_with(|value| *value);
    assert_eq!(missing, Err(TlsError::NotInitialized));

    let panic = catch_unwind(AssertUnwindSafe(|| {
        let _ = RETRY_KEY.try_with_or_init(|| panic!("initializer panic"), |_| ());
    }));
    assert!(panic.is_err());

    let reentrant = Cell::new(None);
    let initialized = RETRY_KEY.try_with_or_init(
        || {
            if let Err(error) = RETRY_KEY.try_with_or_init(|| 31, |_| ()) {
                reentrant.set(Some(error));
            }
            37
        },
        |value| *value,
    );
    assert_eq!(initialized, Ok(37));
    assert_eq!(reentrant.get(), Some(TlsError::Reentrant));

    let panic = catch_unwind(AssertUnwindSafe(|| {
        let _ = RETRY_KEY.try_with(|_| panic!("access panic"));
    }));
    assert!(panic.is_err());
    assert_eq!(RETRY_KEY.try_with(|value| *value), Ok(37));
    assert_eq!(RETRY_ALLOCATOR.allocations.load(Ordering::Relaxed), 2);
    assert_eq!(RETRY_ALLOCATOR.releases.load(Ordering::Relaxed), 1);
}

#[test]
fn allocation_failure_clears_the_sentinel_and_can_be_retried() {
    FAIL_ALLOCATOR.fail.store(true, Ordering::Relaxed);
    let failed = FAIL_KEY.try_with_or_init(|| 41, |value| *value);
    assert!(matches!(failed, Err(TlsError::Allocation(_))));

    FAIL_ALLOCATOR.fail.store(false, Ordering::Relaxed);
    assert_eq!(FAIL_KEY.try_with_or_init(|| 43, |value| *value), Ok(43));
    assert_eq!(FAIL_ALLOCATOR.allocations.load(Ordering::Relaxed), 1);
}

#[cfg(target_os = "windows")]
#[test]
fn fls_state_is_dropped_when_its_fiber_is_deleted() {
    FIBER_DROPS.store(0, Ordering::Relaxed);
    FIBER_INITIALIZED.store(false, Ordering::Relaxed);
    FIBER_RESUMED_WITH_STATE.store(false, Ordering::Relaxed);
    FIBER_RESUME_TARGET.store(null_mut(), Ordering::Relaxed);
    // SAFETY: The test thread has not been converted to a fiber yet; null is a valid parameter.
    let parent = unsafe { ConvertThreadToFiber(null_mut()) };
    assert!(!parent.is_null());
    let _parent_thread = FiberThreadGuard;
    // SAFETY: `parent` is the current fiber and the callback uses the system ABI.
    let fiber = unsafe { CreateFiber(0, initialize_fiber, parent) };
    assert!(!fiber.is_null());

    // SAFETY: Both handles refer to live fibers on this thread; the child switches back to parent.
    unsafe { SwitchToFiber(fiber) };
    assert_eq!(FIBER_ALLOCATOR.allocations.load(Ordering::Relaxed), 1);
    assert!(FIBER_INITIALIZED.load(Ordering::Acquire));
    assert_eq!(FIBER_DROPS.load(Ordering::Relaxed), 0);

    let fiber_address = fiber as usize;
    let migration = thread::spawn(move || {
        // SAFETY: A newly spawned Windows thread has not been converted to a fiber.
        let parent = unsafe { ConvertThreadToFiber(null_mut()) };
        if parent.is_null() {
            return FiberMigrationResult {
                scheduled: false,
                resumed_with_state: false,
                parent_preserved: false,
            };
        }
        let _fiber_thread = FiberThreadGuard;
        let parent_bound = STATIC_FLS.bind(&PARENT).is_ok()
            && FIBER_KEY
                .try_with_or_init(
                    || FiberDropProbe {
                        drops: &PARENT_FIBER_DROPS,
                        marker: 0xBEEF,
                    },
                    |_| (),
                )
                .is_ok();
        let fiber = fiber_address as *mut c_void;
        FIBER_RESUME_TARGET.store(parent, Ordering::Release);
        // SAFETY: The fiber is suspended and ownership is transferred to this thread by join ordering.
        unsafe { SwitchToFiber(fiber) };
        let resumed_with_state = FIBER_RESUMED_WITH_STATE.load(Ordering::Acquire);
        // SAFETY: The migrated fiber switched back to this thread and is now suspended.
        unsafe { DeleteFiber(fiber) };
        let parent_preserved = parent_bound
            && FIBER_KEY.try_with(|value| value.marker) == Ok(0xBEEF)
            && FIBER_DROPS.load(Ordering::Relaxed) == 1
            && PARENT_FIBER_DROPS.load(Ordering::Relaxed) == 0
            && matches!(STATIC_FLS.current(), Ok(Some(value)) if eq(value, &PARENT))
            && STATIC_FLS.begin_detach(&PARENT).is_ok()
            && STATIC_FLS.end_detach().is_ok();
        FiberMigrationResult {
            scheduled: true,
            resumed_with_state,
            parent_preserved,
        }
    })
    .join();
    let migration = match migration {
        Ok(result) => result,
        Err(_) => FiberMigrationResult {
            scheduled: false,
            resumed_with_state: false,
            parent_preserved: false,
        },
    };
    if !migration.scheduled {
        // SAFETY: The fiber remained suspended on its creator thread when migration setup failed.
        unsafe { DeleteFiber(fiber) };
    }

    assert!(migration.scheduled);
    assert!(migration.resumed_with_state);
    assert!(migration.parent_preserved);
    assert_eq!(CHILD.0.load(Ordering::SeqCst), 1);
    assert_eq!(PARENT.0.load(Ordering::SeqCst), 0);
    assert_eq!(FIBER_DROPS.load(Ordering::Relaxed), 1);
    assert_eq!(PARENT_FIBER_DROPS.load(Ordering::Relaxed), 1);
    assert_eq!(FIBER_ALLOCATOR.allocations.load(Ordering::Relaxed), 2);
    assert_eq!(FIBER_ALLOCATOR.releases.load(Ordering::Relaxed), 2);
}
