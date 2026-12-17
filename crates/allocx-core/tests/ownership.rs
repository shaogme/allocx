use core::{
    alloc::Layout,
    cell::Cell,
    ptr::{NonNull, drop_in_place},
};
use std::{
    alloc::{alloc, dealloc},
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, BlockGuard, LiveBlock, RawBuffer, Release,
    ReserveError, ResizeRange, typed::OwnedPrefix,
};

static ZERO_SIZED_DROPS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
struct ReleaseEvent {
    pointer: NonNull<u8>,
    request: AllocRequest,
}

struct TrackingAllocator {
    fail_next: Cell<bool>,
    allocation_count: Cell<usize>,
    release_count: Cell<usize>,
    last_release: Cell<Option<ReleaseEvent>>,
    identity: usize,
}

impl TrackingAllocator {
    fn new(identity: usize) -> Self {
        Self {
            fail_next: Cell::new(false),
            allocation_count: Cell::new(0),
            release_count: Cell::new(0),
            last_release: Cell::new(None),
            identity,
        }
    }

    fn fail_next_allocation(&self) {
        self.fail_next.set(true);
    }

    fn allocation_count(&self) -> usize {
        self.allocation_count.get()
    }

    fn release_count(&self) -> usize {
        self.release_count.get()
    }

    fn last_release(&self) -> Option<ReleaseEvent> {
        self.last_release.get()
    }
}

unsafe impl Allocate for TrackingAllocator {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        if self.fail_next.replace(false) {
            return Err(AllocError::exhausted());
        }
        // SAFETY: `request` contains a valid non-zero layout, and the pointer is released with
        // that same layout by this allocator implementation.
        let pointer = unsafe { alloc(*request.layout()) };
        let Some(pointer) = NonNull::new(pointer) else {
            return Err(AllocError::exhausted());
        };
        self.allocation_count
            .set(self.allocation_count.get().saturating_add(1));
        {
            // SAFETY: The fresh disjoint allocation meets the exact layout.
            Ok(unsafe { LiveBlock::issue(pointer, goal, goal.request().layout().size()) })
        }
    }
}

unsafe impl Release for TrackingAllocator {
    unsafe fn release(&self, current: LiveBlock) {
        let request = current.request();
        let pointer = current.pointer();

        self.last_release
            .set(Some(ReleaseEvent { pointer, request }));
        self.release_count
            .set(self.release_count.get().saturating_add(1));
        // SAFETY: The caller supplies a live block created by this allocator with this exact
        // request. The allocator does not move allocations between allocation and release.
        unsafe { dealloc(pointer.as_ptr(), *request.layout()) };
    }
}

struct DropProbe(Rc<Cell<usize>>);

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_add(1));
    }
}

struct ZeroSizedProbe;

impl Drop for ZeroSizedProbe {
    fn drop(&mut self) {
        ZERO_SIZED_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

struct PanicDropProbe(Rc<Cell<usize>>);

impl Drop for PanicDropProbe {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_add(1));
        panic!("intentional test destructor panic");
    }
}

#[repr(align(128))]
struct OverAligned(u64);

fn request(layout: Layout) -> AllocRequest {
    match AllocRequest::try_new(layout) {
        Ok(request) => request,
        Err(_) => panic!("test layout must be a valid non-zero allocation request"),
    }
}

fn layout(size: usize, alignment: usize) -> Layout {
    match Layout::from_size_align(size, alignment) {
        Ok(layout) => layout,
        Err(_) => panic!("test layout must be valid"),
    }
}

fn request_for<T>(count: usize) -> AllocRequest {
    match Layout::array::<T>(count) {
        Ok(layout) => request(layout),
        Err(_) => panic!("test array layout must be representable"),
    }
}

#[test]
fn block_guard_releases_exact_request_once_and_transfer_disarms_it() {
    let allocator = TrackingAllocator::new(1);
    let original_request = request(layout(13, 32));

    let guard = match BlockGuard::try_new(&allocator, original_request) {
        Ok(guard) => guard,
        Err(_) => panic!("test allocation must succeed"),
    };
    let guarded_pointer = guard.pointer();
    assert_eq!(guard.request(), original_request);
    drop(guard);

    assert_eq!(allocator.release_count(), 1);
    let released = match allocator.last_release() {
        Some(released) => released,
        None => panic!("the guard must release its allocation"),
    };
    assert_eq!(released.pointer, guarded_pointer);
    assert_eq!(released.request, original_request);

    let guard = match BlockGuard::try_new(&allocator, original_request) {
        Ok(guard) => guard,
        Err(_) => panic!("test allocation must succeed"),
    };
    let (_, pointer) = guard.into_raw_parts();
    let transferred_request = pointer.request();
    assert_eq!(allocator.release_count(), 1);
    assert_eq!(transferred_request, original_request);
    // SAFETY: `into_raw_parts` transferred this unique live block and its exact request.
    unsafe { allocator.release(pointer) };
    assert_eq!(allocator.release_count(), 2);
}

#[test]
fn block_guard_and_raw_buffer_return_failures_without_losing_allocator_ownership() {
    let allocator = TrackingAllocator::new(2);
    allocator.fail_next_allocation();
    let original_request = request(Layout::new::<u64>());
    assert_eq!(
        BlockGuard::try_new(&allocator, original_request).err(),
        Some(AllocError::exhausted())
    );
    assert_eq!(allocator.release_count(), 0);

    let allocator = TrackingAllocator::new(3);
    allocator.fail_next_allocation();
    let (error, allocator) =
        match RawBuffer::<u64, _>::try_with_capacity_recovering_allocator(1, allocator) {
            Ok(_) => panic!("injected allocation failure must be returned"),
            Err(failure) => failure,
        };
    assert_eq!(error, ReserveError::Alloc(AllocError::exhausted()));
    assert_eq!(allocator.identity, 3);
    assert_eq!(allocator.release_count(), 0);
}

#[test]
fn raw_buffer_handles_empty_zst_overaligned_and_overflow_cases() {
    let empty_allocator = TrackingAllocator::new(4);
    let empty = match RawBuffer::<u64, _>::try_with_capacity(0, empty_allocator) {
        Ok(buffer) => buffer,
        Err(_) => panic!("zero capacity does not allocate"),
    };
    assert_eq!(empty.capacity(), 0);
    assert_eq!(empty.allocator().allocation_count(), 0);
    drop(empty);

    let zero_sized_allocator = TrackingAllocator::new(5);
    let zero_sized = RawBuffer::<ZeroSizedProbe, _>::new(zero_sized_allocator);
    assert_eq!(zero_sized.capacity(), usize::MAX);
    assert_eq!(zero_sized.allocator().allocation_count(), 0);
    drop(zero_sized);

    let over_aligned_allocator = TrackingAllocator::new(6);
    let over_aligned =
        match RawBuffer::<OverAligned, _>::try_with_capacity(2, &over_aligned_allocator) {
            Ok(buffer) => buffer,
            Err(_) => panic!("over-aligned allocation must succeed"),
        };
    assert_eq!(over_aligned.as_ptr() as usize % 128, 0);
    drop(over_aligned);
    assert_eq!(over_aligned_allocator.allocation_count(), 1);
    assert_eq!(over_aligned_allocator.release_count(), 1);
    let over_aligned_release = match over_aligned_allocator.last_release() {
        Some(released) => released,
        None => panic!("dropping RawBuffer must release its block"),
    };
    assert_eq!(over_aligned_release.request, request_for::<OverAligned>(2));

    let shrinking_allocator = TrackingAllocator::new(10);
    let mut shrinking = match RawBuffer::<u8, _>::try_with_capacity(2, &shrinking_allocator) {
        Ok(buffer) => buffer,
        Err(_) => panic!("test allocation must succeed"),
    };
    // SAFETY: The buffer has no initialized values, and zero capacity releases its unique block.
    assert_eq!(unsafe { shrinking.try_set_capacity(0, 0) }, Ok(()));
    assert_eq!(shrinking.capacity(), 0);
    assert_eq!(shrinking_allocator.release_count(), 1);
    drop(shrinking);
    assert_eq!(shrinking_allocator.release_count(), 1);

    let overflow_allocator = TrackingAllocator::new(7);
    let (error, overflow_allocator) =
        match RawBuffer::<u64, _>::try_with_capacity_recovering_allocator(
            usize::MAX,
            overflow_allocator,
        ) {
            Ok(_) => panic!("an overflowing array layout must fail"),
            Err(failure) => failure,
        };
    assert_eq!(error, ReserveError::CapacityOverflow);
    assert_eq!(overflow_allocator.identity, 7);
    assert_eq!(overflow_allocator.allocation_count(), 0);
}

#[test]
fn raw_buffer_growth_failure_is_atomic_and_success_releases_the_exact_old_request() {
    let allocator = TrackingAllocator::new(8);
    let mut buffer = match RawBuffer::<OverAligned, _>::try_with_capacity(2, allocator) {
        Ok(buffer) => buffer,
        Err(_) => panic!("initial test allocation must succeed"),
    };
    let original_pointer = buffer.as_mut_ptr();
    // SAFETY: The two slots are writable and uninitialized, and the buffer uniquely owns them.
    unsafe {
        original_pointer.write(OverAligned(11));
        original_pointer.add(1).write(OverAligned(22));
    }

    buffer.allocator().fail_next_allocation();
    // SAFETY: Slots 0 and 1 are the complete initialized prefix and are uniquely owned; the test
    // does not access them while the resize operation is running.
    let error = unsafe { buffer.try_set_capacity(4, 2) };
    assert_eq!(error, Err(ReserveError::Alloc(AllocError::exhausted())));
    assert_eq!(buffer.capacity(), 2);
    assert_eq!(buffer.as_mut_ptr(), original_pointer);
    // SAFETY: A failed resize leaves the original initialized prefix unchanged.
    assert_eq!(unsafe { (*buffer.as_ptr()).0 }, 11);

    // SAFETY: The same complete initialized prefix remains uniquely owned and is not accessed
    // during this successful resize.
    assert_eq!(unsafe { buffer.try_set_capacity(4, 2) }, Ok(()));
    assert_eq!(buffer.capacity(), 4);
    assert_eq!(buffer.as_ptr() as usize % 128, 0);
    // SAFETY: The resize copied the two initialized values into the new prefix.
    assert_eq!(unsafe { (*buffer.as_ptr()).0 }, 11);
    // SAFETY: Slot 1 belongs to the newly allocated buffer and remains initialized.
    assert_eq!(unsafe { (*buffer.as_ptr().add(1)).0 }, 22);
    assert_eq!(buffer.allocator().release_count(), 1);
    let old_release = match buffer.allocator().last_release() {
        Some(released) => released,
        None => panic!("growth must release the old block"),
    };
    assert_eq!(old_release.pointer.as_ptr(), original_pointer.cast::<u8>());
    assert_eq!(old_release.request, request_for::<OverAligned>(2));

    // SAFETY: These are the only initialized values remaining in the buffer.
    unsafe {
        drop_in_place(buffer.as_mut_ptr());
        drop_in_place(buffer.as_mut_ptr().add(1));
    }
    drop(buffer);
}

#[test]
fn release_resize_helper_preserves_multiple_ranges_and_accepts_empty_ranges() {
    let allocator = TrackingAllocator::new(11);
    let old = request(layout(8, 8));
    let new = request(layout(10, 8));
    let mut pointer = allocator
        .try_allocate(old.exact())
        .unwrap_or_else(|error| panic!("old allocation failed: {error}"));
    // SAFETY: The allocation covers eight uniquely owned writable bytes.
    unsafe {
        pointer.pointer().as_ptr().write_bytes(0xEE, 8);
        pointer.pointer().as_ptr().add(1).write(0x21);
        pointer.pointer().as_ptr().add(2).write(0x22);
        pointer.pointer().as_ptr().add(5).write(0x25);
        pointer.pointer().as_ptr().add(6).write(0x26);
    }
    let ranges = [
        ResizeRange {
            source_offset: 1,
            destination_offset: 0,
            len: 2,
        },
        ResizeRange {
            source_offset: 5,
            destination_offset: 4,
            len: 2,
        },
        ResizeRange {
            source_offset: 8,
            destination_offset: 10,
            len: 0,
        },
    ];
    // SAFETY: The two ranges contain the complete initialized values to preserve, and the empty
    // range points at the ends of the exact old and new requests.
    let previous = pointer.pointer();
    // SAFETY: The owner and complete checked mapping are unique.
    unsafe { allocator.try_resize(&mut pointer, new.exact(), &ranges) }
        .unwrap_or_else(|error| panic!("range resize failed: {error}"));
    let resized = pointer;
    assert_ne!(resized.pointer(), previous);
    // SAFETY: The successful mapping initialized these four destination bytes.
    unsafe {
        assert_eq!(resized.pointer().as_ptr().read(), 0x21);
        assert_eq!(resized.pointer().as_ptr().add(1).read(), 0x22);
        assert_eq!(resized.pointer().as_ptr().add(4).read(), 0x25);
        assert_eq!(resized.pointer().as_ptr().add(5).read(), 0x26);
    }
    assert_eq!(allocator.release_count(), 1);
    // SAFETY: Resize returned the unique new owner with its exact request.
    unsafe { allocator.release(resized) };
}

#[test]
fn release_resize_helper_rejects_invalid_ranges_before_allocating() {
    let allocator = TrackingAllocator::new(12);
    let old = request(layout(8, 8));
    let new = request(layout(8, 8));
    let mut pointer = allocator
        .try_allocate(old.exact())
        .unwrap_or_else(|error| panic!("old allocation failed: {error}"));
    // SAFETY: The allocation covers eight uniquely owned writable bytes.
    unsafe { pointer.pointer().as_ptr().write_bytes(0x6D, 8) };
    let invalid_ranges = [
        [
            ResizeRange {
                source_offset: usize::MAX,
                destination_offset: 0,
                len: 1,
            },
            ResizeRange {
                source_offset: 0,
                destination_offset: 0,
                len: 0,
            },
        ],
        [
            ResizeRange {
                source_offset: 0,
                destination_offset: 0,
                len: 4,
            },
            ResizeRange {
                source_offset: 2,
                destination_offset: 4,
                len: 2,
            },
        ],
        [
            ResizeRange {
                source_offset: 0,
                destination_offset: 0,
                len: 2,
            },
            ResizeRange {
                source_offset: 4,
                destination_offset: 1,
                len: 2,
            },
        ],
        [
            ResizeRange {
                source_offset: 7,
                destination_offset: 0,
                len: 2,
            },
            ResizeRange {
                source_offset: 0,
                destination_offset: 0,
                len: 0,
            },
        ],
    ];
    for ranges in &invalid_ranges {
        // SAFETY: Invalid metadata is rejected before the helper accesses either allocation; the
        // old allocation remains the unique owner for the following cases.
        assert_eq!(
            unsafe { allocator.try_resize(&mut pointer, new.exact(), ranges) },
            Err(AllocError::corrupt_state())
        );
    }
    assert_eq!(allocator.allocation_count(), 1);
    assert_eq!(allocator.release_count(), 0);
    // SAFETY: Range validation failures preserve the original allocation and initialized byte.
    assert_eq!(unsafe { pointer.pointer().as_ptr().read() }, 0x6D);
    // SAFETY: This is still the unique old owner.
    unsafe { allocator.release(pointer) };
}

#[test]
fn circular_resize_linearizes_the_complete_initialized_range() {
    let allocator = TrackingAllocator::new(9);
    let mut buffer = match RawBuffer::<u32, _>::try_with_capacity(4, allocator) {
        Ok(buffer) => buffer,
        Err(_) => panic!("initial test allocation must succeed"),
    };
    let pointer = buffer.as_mut_ptr();
    // SAFETY: Slots 3, 0, and 1 are distinct writable slots in the owned allocation.
    unsafe {
        pointer.add(3).write(7);
        pointer.write(8);
        pointer.add(1).write(9);
    }

    // SAFETY: The circular range beginning at slot 3 contains exactly the three initialized
    // values; no other slot is initialized or accessed during the move.
    assert_eq!(unsafe { buffer.try_set_capacity_circular(6, 3, 3) }, Ok(()));
    // SAFETY: The moved logical sequence occupies the initialized prefix of the new allocation.
    assert_eq!(unsafe { *buffer.as_ptr() }, 7);
    // SAFETY: The second moved value occupies the second initialized slot.
    assert_eq!(unsafe { *buffer.as_ptr().add(1) }, 8);
    // SAFETY: The third moved value occupies the third initialized slot.
    assert_eq!(unsafe { *buffer.as_ptr().add(2) }, 9);
    drop(buffer);
}

#[test]
fn owned_prefix_drops_only_its_prefix_and_returns_full_capacity_input() {
    let drops = Rc::new(Cell::new(0));
    let mut guard =
        OwnedPrefix::try_with_capacity_recovering_allocator(1, TrackingAllocator::new(1))
            .unwrap_or_else(|_| panic!("allocation must succeed"));
    assert_eq!(guard.len(), 0);
    assert!(
        guard
            .try_push_reserved(DropProbe(Rc::clone(&drops)))
            .is_ok()
    );
    let returned = match guard.try_push_reserved(DropProbe(Rc::clone(&drops))) {
        Ok(()) => panic!("a full guard must return the input value"),
        Err(value) => value,
    };
    assert_eq!(guard.len(), 1);
    assert_eq!(drops.get(), 0);
    drop(returned);
    assert_eq!(drops.get(), 1);
    drop(guard);
    assert_eq!(drops.get(), 2);
}

#[test]
fn owned_prefix_consumption_transfers_the_prefix_and_zst_values_are_counted_logically() {
    let drops = Rc::new(Cell::new(0));
    let mut guard =
        OwnedPrefix::try_with_capacity_recovering_allocator(2, TrackingAllocator::new(2))
            .unwrap_or_else(|_| panic!("allocation must succeed"));
    assert!(
        guard
            .try_push_reserved(DropProbe(Rc::clone(&drops)))
            .is_ok()
    );
    assert!(
        guard
            .try_push_reserved(DropProbe(Rc::clone(&drops)))
            .is_ok()
    );
    let values = guard.into_remainder();
    assert_eq!(values.len(), 2);
    assert_eq!(drops.get(), 0);
    drop(values);
    assert_eq!(drops.get(), 2);

    ZERO_SIZED_DROPS.store(0, Ordering::SeqCst);
    let mut zero_sized = OwnedPrefix::new(TrackingAllocator::new(3));
    assert!(zero_sized.try_push_reserved(ZeroSizedProbe).is_ok());
    assert!(zero_sized.try_push_reserved(ZeroSizedProbe).is_ok());
    assert!(zero_sized.try_push_reserved(ZeroSizedProbe).is_ok());
    assert_eq!(zero_sized.len(), 3);
    drop(zero_sized);
    assert_eq!(ZERO_SIZED_DROPS.load(Ordering::SeqCst), 3);
}

#[test]
fn owned_prefix_uses_the_initialized_count_before_running_a_panicking_drop() {
    let drops = Rc::new(Cell::new(0));
    let mut guard =
        OwnedPrefix::try_with_capacity_recovering_allocator(1, TrackingAllocator::new(4))
            .unwrap_or_else(|_| panic!("allocation must succeed"));
    assert!(
        guard
            .try_push_reserved(PanicDropProbe(Rc::clone(&drops)))
            .is_ok()
    );
    let result = catch_unwind(AssertUnwindSafe(|| drop(guard)));
    assert!(result.is_err());
    assert_eq!(drops.get(), 1);
}
