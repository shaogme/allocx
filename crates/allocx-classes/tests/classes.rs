use core::{
    alloc::Layout,
    cell::Cell,
    mem::MaybeUninit,
    ptr::{NonNull, addr_of_mut},
};
use std::{
    alloc::{alloc, dealloc},
    slice::from_raw_parts,
};

use allocx_classes::{ClassTableError, SizeClass, SizeClasses};
use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput,
    LiveBlock, MemoryStats, Release, ResizeRange,
};
use allocx_testkit::{
    AllocatorFactory, ConformanceOptions, ConformanceRunner, ModelAllocator, ModelConfig,
};

type ConformanceClasses = SizeClasses<'static, 1, dyn Release>;

static mut CLASS_BACKEND: MaybeUninit<ModelAllocator> = MaybeUninit::uninit();
static mut LARGE_BACKEND: MaybeUninit<ModelAllocator> = MaybeUninit::uninit();

struct ClassesFactory {
    initialized: bool,
}

impl Drop for ClassesFactory {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: ConformanceRunner drops the SizeClasses handle before dropping its factory.
            unsafe {
                addr_of_mut!(CLASS_BACKEND)
                    .cast::<ModelAllocator>()
                    .drop_in_place();
                addr_of_mut!(LARGE_BACKEND)
                    .cast::<ModelAllocator>()
                    .drop_in_place();
            }
        }
    }
}

impl AllocatorFactory for ClassesFactory {
    type Allocator = ConformanceClasses;

    fn create(&mut self) -> Result<Self::Allocator, AllocError> {
        if self.initialized {
            return Err(AllocError::corrupt_state());
        }
        let config = ModelConfig {
            region_bytes: 4096,
            max_alignment: 256,
            max_metadata_records: 64,
        };
        let class = ModelAllocator::new(config).map_err(|_| AllocError::metadata_exhausted())?;
        let large = ModelAllocator::new(config).map_err(|_| AllocError::metadata_exhausted())?;
        let class_pointer = addr_of_mut!(CLASS_BACKEND).cast::<ModelAllocator>();
        let large_pointer = addr_of_mut!(LARGE_BACKEND).cast::<ModelAllocator>();
        // SAFETY: This test creates one router at a time and these static slots are its unique
        // backend storage until the runner drops the router and this factory reclaims both values.
        // SAFETY: Both pointers target the test's uninitialized static backend slots.
        unsafe {
            class_pointer.write(class);
            large_pointer.write(large);
        }
        self.initialized = true;
        // SAFETY: The two references point to distinct initialized static backend values.
        let class: &'static mut dyn Release = unsafe { &mut *class_pointer };
        // SAFETY: The two references point to distinct initialized static backend values.
        let large: &'static mut dyn Release = unsafe { &mut *large_pointer };
        // SAFETY: Each model allocator owns a separate host-allocated region.
        unsafe {
            SizeClasses::try_new(
                [SizeClass {
                    slot_size: 64,
                    slot_align: 32,
                    allocator: class,
                }],
                large,
            )
        }
        .map_err(|_| AllocError::unsupported_layout())
    }

    fn supports(&self, layout: Layout) -> bool {
        layout.size() <= 1024 && layout.align() <= 256
    }
}

#[derive(Default)]
struct Activity {
    allocations: Cell<usize>,
    releases: Cell<usize>,
    last_allocation: Cell<Option<(usize, usize)>>,
    last_release: Cell<Option<(usize, usize)>>,
}

struct TestAllocator<'a> {
    activity: &'a Activity,
    failure: Option<AllocError>,
}

impl<'a> TestAllocator<'a> {
    fn new(activity: &'a Activity) -> Self {
        Self {
            activity,
            failure: None,
        }
    }

    fn failing(activity: &'a Activity, error: AllocError) -> Self {
        Self {
            activity,
            failure: Some(error),
        }
    }
}

fn request(size: usize, align: usize) -> AllocRequest {
    let layout = match Layout::from_size_align(size, align) {
        Ok(layout) => layout,
        Err(_) => panic!("test layout must be valid"),
    };
    match AllocRequest::try_new(layout) {
        Ok(request) => request,
        Err(_) => panic!("test allocation request must be non-zero"),
    }
}

fn table_error<'backend, 'activity, const N: usize>(
    classes: [SizeClass<'backend, TestAllocator<'activity>>; N],
    large: &'backend mut TestAllocator<'activity>,
) -> ClassTableError {
    // SAFETY: All test backends allocate through the host allocator, which separates live blocks.
    match unsafe { SizeClasses::try_new(classes, large) } {
        Ok(_) => panic!("invalid class table must be rejected"),
        Err(error) => error,
    }
}

// SAFETY: System allocation returns a unique block for each successful call.
unsafe impl Allocate for TestAllocator<'_> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        self.activity
            .allocations
            .set(self.activity.allocations.get() + 1);
        self.activity
            .last_allocation
            .set(Some((request.layout().size(), request.layout().align())));
        if let Some(error) = self.failure {
            return Err(error);
        }
        // SAFETY: AllocRequest always contains a valid non-zero Layout.
        let pointer = unsafe { alloc(*request.layout()) };
        let pointer = NonNull::new(pointer).ok_or(AllocError::exhausted())?;
        {
            // SAFETY: The fresh disjoint allocation meets the exact layout.
            Ok(unsafe { LiveBlock::issue(pointer, goal, goal.request().layout().size()) })
        }
    }
}

// SAFETY: The caller supplies the exact pointer/request pair returned by this backend.
unsafe impl Release for TestAllocator<'_> {
    unsafe fn release(&self, current: LiveBlock) {
        let request = current.request();
        let pointer = current.pointer();

        self.activity.releases.set(self.activity.releases.get() + 1);
        self.activity
            .last_release
            .set(Some((request.layout().size(), request.layout().align())));
        // SAFETY: The Release contract guarantees this pointer came from this allocator.
        unsafe { dealloc(pointer.as_ptr(), *request.layout()) };
    }
}

impl Inspect for TestAllocator<'_> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        output.push_node(
            "classes-test::TestAllocator",
            None,
            parent,
            MemoryStats::default(),
        );
    }
}

#[test]
fn validates_nonzero_sizes_power_of_two_alignments_and_strict_pair_order() {
    let small_activity = Activity::default();
    let large_activity = Activity::default();
    let mut small = TestAllocator::new(&small_activity);
    let mut large = TestAllocator::new(&large_activity);
    assert_eq!(
        table_error(
            [SizeClass {
                slot_size: 0,
                slot_align: 8,
                allocator: &mut small,
            }],
            &mut large,
        ),
        ClassTableError::InvalidSize
    );

    let invalid_alignment_activity = Activity::default();
    let invalid_alignment_large_activity = Activity::default();
    let mut invalid_alignment = TestAllocator::new(&invalid_alignment_activity);
    let mut invalid_alignment_large = TestAllocator::new(&invalid_alignment_large_activity);
    assert_eq!(
        table_error(
            [SizeClass {
                slot_size: 8,
                slot_align: 3,
                allocator: &mut invalid_alignment,
            }],
            &mut invalid_alignment_large,
        ),
        ClassTableError::InvalidAlignment
    );

    let order_activity = Activity::default();
    let order_second_activity = Activity::default();
    let order_large_activity = Activity::default();
    let mut out_of_order_first = TestAllocator::new(&order_activity);
    let mut out_of_order_second = TestAllocator::new(&order_second_activity);
    let mut order_large = TestAllocator::new(&order_large_activity);
    assert_eq!(
        table_error(
            [
                SizeClass {
                    slot_size: 32,
                    slot_align: 8,
                    allocator: &mut out_of_order_first,
                },
                SizeClass {
                    slot_size: 16,
                    slot_align: 16,
                    allocator: &mut out_of_order_second,
                },
            ],
            &mut order_large,
        ),
        ClassTableError::UnsortedOrDuplicate
    );

    let duplicate_activity = Activity::default();
    let duplicate_second_activity = Activity::default();
    let duplicate_large_activity = Activity::default();
    let mut duplicate_first = TestAllocator::new(&duplicate_activity);
    let mut duplicate_second = TestAllocator::new(&duplicate_second_activity);
    let mut duplicate_large = TestAllocator::new(&duplicate_large_activity);
    assert_eq!(
        table_error(
            [
                SizeClass {
                    slot_size: 16,
                    slot_align: 8,
                    allocator: &mut duplicate_first,
                },
                SizeClass {
                    slot_size: 16,
                    slot_align: 8,
                    allocator: &mut duplicate_second,
                },
            ],
            &mut duplicate_large,
        ),
        ClassTableError::UnsortedOrDuplicate
    );
}

#[test]
fn routes_by_smallest_compatible_size_then_alignment_and_releases_original_request() {
    let first_activity = Activity::default();
    let second_activity = Activity::default();
    let third_activity = Activity::default();
    let large_activity = Activity::default();
    let mut first = TestAllocator::new(&first_activity);
    let mut second = TestAllocator::new(&second_activity);
    let mut third = TestAllocator::new(&third_activity);
    let mut large = TestAllocator::new(&large_activity);
    // SAFETY: Each test backend returns distinct live blocks from the host allocator.
    let router = match unsafe {
        SizeClasses::try_new(
            [
                SizeClass {
                    slot_size: 16,
                    slot_align: 8,
                    allocator: &mut first,
                },
                SizeClass {
                    slot_size: 16,
                    slot_align: 16,
                    allocator: &mut second,
                },
                SizeClass {
                    slot_size: 32,
                    slot_align: 16,
                    allocator: &mut third,
                },
            ],
            &mut large,
        )
    } {
        Ok(router) => router,
        Err(_) => panic!("strictly ordered classes must be accepted"),
    };

    let first_request = request(12, 8);
    let first_pointer = match router.try_allocate(first_request.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("first class must allocate"),
    };
    assert_eq!(first_activity.last_allocation.get(), Some((12, 8)));
    // SAFETY: This is the unique block returned for first_request.
    unsafe { router.release(first_pointer) };
    assert_eq!(first_activity.last_release.get(), Some((12, 8)));

    let second_request = request(8, 16);
    let second_pointer = match router.try_allocate(second_request.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("alignment-specific class must allocate"),
    };
    assert_eq!(second_activity.last_allocation.get(), Some((8, 16)));
    // SAFETY: This is the unique block returned for second_request.
    unsafe { router.release(second_pointer) };
    assert_eq!(second_activity.last_release.get(), Some((8, 16)));

    let third_request = request(30, 16);
    let third_pointer = match router.try_allocate(third_request.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("larger compatible class must allocate"),
    };
    assert_eq!(third_activity.last_allocation.get(), Some((30, 16)));
    // SAFETY: This is the unique block returned for third_request.
    unsafe { router.release(third_pointer) };
    assert_eq!(third_activity.last_release.get(), Some((30, 16)));

    let large_request = request(33, 16);
    let large_pointer = match router.try_allocate(large_request.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("large-object backend must allocate"),
    };
    assert_eq!(large_activity.last_allocation.get(), Some((33, 16)));
    // SAFETY: This is the unique block returned for large_request.
    unsafe { router.release(large_pointer) };
    assert_eq!(large_activity.last_release.get(), Some((33, 16)));

    let over_aligned_request = request(8, 32);
    let over_aligned_pointer = match router.try_allocate(over_aligned_request.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("over-aligned objects must route to the large backend"),
    };
    assert_eq!(large_activity.last_allocation.get(), Some((8, 32)));
    // SAFETY: This is the unique block returned for over_aligned_request.
    unsafe { router.release(over_aligned_pointer) };
    assert_eq!(large_activity.last_release.get(), Some((8, 32)));
    assert_eq!(first_activity.allocations.get(), 1);
    assert_eq!(second_activity.allocations.get(), 1);
    assert_eq!(third_activity.allocations.get(), 1);
    assert_eq!(large_activity.allocations.get(), 2);
}

#[test]
fn empty_table_routes_every_request_to_large_backend() {
    let large_activity = Activity::default();
    let mut large = TestAllocator::new(&large_activity);
    // SAFETY: The empty table routes every request to its single backend.
    let router = match unsafe { SizeClasses::<0, _>::try_new([], &mut large) } {
        Ok(router) => router,
        Err(_) => panic!("an empty class table is valid"),
    };
    let original = request(3, 2);
    let pointer = match router.try_allocate(original.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the large backend must receive every request"),
    };
    assert_eq!(large_activity.last_allocation.get(), Some((3, 2)));
    // SAFETY: This is the unique block returned by the large backend for original.
    unsafe { router.release(pointer) };
    assert_eq!(large_activity.last_release.get(), Some((3, 2)));
}

#[test]
fn selected_backend_error_is_returned_without_trying_large_backend() {
    let class_activity = Activity::default();
    let large_activity = Activity::default();
    let mut class = TestAllocator::failing(&class_activity, AllocError::unsupported_layout());
    let mut large = TestAllocator::new(&large_activity);
    // SAFETY: Both test backends return distinct live blocks from the host allocator.
    let router = match unsafe {
        SizeClasses::try_new(
            [SizeClass {
                slot_size: 16,
                slot_align: 8,
                allocator: &mut class,
            }],
            &mut large,
        )
    } {
        Ok(router) => router,
        Err(_) => panic!("valid class must be accepted"),
    };
    assert_eq!(
        router
            .try_allocate(request(8, 8).exact())
            .expect_err("operation must reject this request"),
        AllocError::unsupported_layout()
    );
    assert_eq!(class_activity.allocations.get(), 1);
    assert_eq!(large_activity.allocations.get(), 0);
}

#[test]
fn inspect_outputs_router_and_indexed_backend_subtrees() {
    let class_activity = Activity::default();
    let large_activity = Activity::default();
    let mut class = TestAllocator::new(&class_activity);
    let mut large = TestAllocator::new(&large_activity);
    // SAFETY: Both test backends return distinct live blocks from the host allocator.
    let router = unsafe {
        SizeClasses::try_new(
            [SizeClass {
                slot_size: 16,
                slot_align: 8,
                allocator: &mut class,
            }],
            &mut large,
        )
    }
    .unwrap_or_else(|_| panic!("valid class table must be accepted"));
    let mut nodes = [None; 5];
    let mut counters = [None; 0];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    let report = output.capture(&router);
    assert_eq!(report.nodes_written(), 5);
    assert!(!report.nodes_truncated());
    assert!(!report.counters_truncated());
    assert_eq!(output.nodes().len(), 5);
    let expected_components = [
        "allocx-classes::SizeClasses",
        "allocx-classes::class",
        "classes-test::TestAllocator",
        "allocx-classes::large",
        "classes-test::TestAllocator",
    ];
    let expected_parents = [None, Some(0), Some(1), Some(0), Some(3)];
    let expected_instances = [None, Some(0), None, Some(1), None];
    for (((slot, expected_component), expected_parent), expected_instance) in output
        .nodes()
        .iter()
        .zip(expected_components)
        .zip(expected_parents)
        .zip(expected_instances)
    {
        let node = slot
            .as_ref()
            .unwrap_or_else(|| panic!("complete inspect subtree must contain every node"));
        assert_eq!(node.component(), expected_component);
        assert_eq!(
            node.parent().map(InspectNodeIndex::as_usize),
            expected_parent
        );
        assert_eq!(node.instance_index(), expected_instance);
    }
}

#[test]
fn moving_resize_routes_new_request_and_releases_old_owner_after_copy() {
    let class_activity = Activity::default();
    let large_activity = Activity::default();
    let mut class = TestAllocator::new(&class_activity);
    let mut large = TestAllocator::new(&large_activity);
    // SAFETY: Both test backends return distinct live blocks from the host allocator.
    let router = unsafe {
        SizeClasses::try_new(
            [SizeClass {
                slot_size: 16,
                slot_align: 8,
                allocator: &mut class,
            }],
            &mut large,
        )
    }
    .unwrap_or_else(|_| panic!("valid class table must be accepted"));
    let old = request(8, 8);
    let new = request(32, 8);
    let mut pointer = router
        .try_allocate(old.exact())
        .unwrap_or_else(|error| panic!("class allocation failed: {error}"));
    // SAFETY: The unique old allocation covers the initialized eight-byte prefix.
    unsafe { pointer.pointer().as_ptr().write_bytes(0x72, 8) };
    // SAFETY: Resize obtains the large-backend replacement before releasing the class owner.
    let ranges = [ResizeRange {
        source_offset: 0,
        destination_offset: 0,
        len: 8,
    }];
    unsafe { router.try_resize(&mut pointer, new.exact(), &ranges) }
        .unwrap_or_else(|error| panic!("router resize failed: {error}"));
    // SAFETY: Successful resize preserves the initialized prefix.
    assert!(
        unsafe { from_raw_parts(pointer.pointer().as_ptr(), 8) }
            .iter()
            .all(|byte| *byte == 0x72)
    );
    assert_eq!(class_activity.releases.get(), 1);
    assert_eq!(large_activity.allocations.get(), 1);
    // SAFETY: The moved pointer is owned by the large backend for the new request.
    unsafe { router.release(pointer) };
    assert_eq!(large_activity.releases.get(), 1);
}

#[test]
fn moving_resize_failure_keeps_the_old_backend_owner_live() {
    let class_activity = Activity::default();
    let large_activity = Activity::default();
    let mut class = TestAllocator::new(&class_activity);
    let mut large = TestAllocator::failing(&large_activity, AllocError::exhausted());
    // SAFETY: Both test backends return distinct live blocks from the host allocator.
    let router = unsafe {
        SizeClasses::try_new(
            [SizeClass {
                slot_size: 16,
                slot_align: 8,
                allocator: &mut class,
            }],
            &mut large,
        )
    }
    .unwrap_or_else(|_| panic!("valid class table must be accepted"));
    let old = request(8, 8);
    let new = request(32, 8);
    let mut pointer = router
        .try_allocate(old.exact())
        .unwrap_or_else(|error| panic!("class allocation failed: {error}"));
    // SAFETY: The unique old allocation covers the initialized eight-byte prefix.
    unsafe { pointer.pointer().as_ptr().write_bytes(0xD1, 8) };
    let ranges = [ResizeRange {
        source_offset: 0,
        destination_offset: 0,
        len: 8,
    }];
    // SAFETY: Failed replacement allocation must leave the original allocation untouched.
    assert_eq!(
        unsafe { router.try_resize(&mut pointer, new.exact(), &ranges) },
        Err(AllocError::exhausted())
    );
    // SAFETY: The failed resize preserves the original initialized bytes and pointer owner.
    assert!(
        unsafe { from_raw_parts(pointer.pointer().as_ptr(), 8) }
            .iter()
            .all(|byte| *byte == 0xD1)
    );
    assert_eq!(class_activity.releases.get(), 0);
    // SAFETY: The old request still selects its original class backend.
    unsafe { router.release(pointer) };
    assert_eq!(class_activity.releases.get(), 1);
}

#[test]
fn passes_allocx_testkit_allocation_and_release_conformance() {
    let options = ConformanceOptions {
        seed: 0x000C_1A55,
        steps: 128,
        max_live_blocks: 8,
        max_request_size: 96,
        max_alignment: 64,
    };
    let mut runner = ConformanceRunner::new(ClassesFactory { initialized: false }, options);
    let report = runner.run();
    drop(runner);
    assert_eq!(report.cases_run, report.cases_passed);
    assert!(report.failures.is_empty());
    assert!(report.skipped_cases.is_empty());
}
