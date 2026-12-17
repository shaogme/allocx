use core::{
    alloc::Layout,
    mem::MaybeUninit,
    sync::atomic::{AtomicUsize, Ordering},
};
use std::{
    cell::Cell,
    num::NonZeroUsize,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Mutex, PoisonError},
    vec::Vec,
};

use allocx_arena::{Arena, Bump};
use allocx_buffer::BufferSource;
use allocx_core::{AllocError, AllocRequest, Allocate, Release, ReserveError};
use allocx_deque::{InsertErrorKind, LinkedList, VecDeque};
use allocx_testkit::{
    FaultInjectingAllocator, ModelAllocator, ModelConfig, TraceEvent, TracingAllocator,
};

struct DequeZst;

static DEQUE_ZST_DROPS: AtomicUsize = AtomicUsize::new(0);
static DEQUE_ZST_DROPS_LOCK: Mutex<()> = Mutex::new(());

impl Drop for DequeZst {
    fn drop(&mut self) {
        DEQUE_ZST_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

struct LinkedListZst;

static LINKED_LIST_ZST_DROPS: AtomicUsize = AtomicUsize::new(0);

impl Drop for LinkedListZst {
    fn drop(&mut self) {
        LINKED_LIST_ZST_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

struct PanicDrop<'a> {
    id: usize,
    drops: &'a Cell<usize>,
}

impl Drop for PanicDrop<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
        if self.id == 3 {
            panic!("selected payload drop panic");
        }
    }
}

fn request(size: usize) -> AllocRequest {
    let layout = match Layout::from_size_align(size, 1) {
        Ok(layout) => layout,
        Err(_) => panic!("test layout must be valid"),
    };
    match AllocRequest::try_new(layout) {
        Ok(request) => request,
        Err(_) => panic!("test request must be non-zero"),
    }
}

fn arena(storage: &mut [MaybeUninit<u8>]) -> Arena<BufferSource<'_>> {
    let capacity = storage.len();
    match Arena::try_new_in(BufferSource::new(storage), request(capacity), Bump) {
        Ok(arena) => arena,
        Err(_) => panic!("test buffer must create an arena"),
    }
}

#[test]
fn wraparound_growth_moves_values_in_logical_order() {
    let mut storage = [const { MaybeUninit::uninit() }; 2048];
    let mut arena = arena(&mut storage);
    let mut deque = match VecDeque::try_with_capacity_in(5, &arena) {
        Ok(deque) => deque,
        Err(_) => panic!("initial allocation must fit"),
    };
    for value in 0..5 {
        assert!(deque.try_push_back(value).is_ok());
    }
    assert_eq!(deque.pop_front(), Some(0));
    assert_eq!(deque.pop_front(), Some(1));
    assert!(deque.try_push_back(5).is_ok());
    assert!(deque.try_push_back(6).is_ok());
    assert_eq!(
        [
            deque.get(0),
            deque.get(1),
            deque.get(2),
            deque.get(3),
            deque.get(4),
        ],
        [Some(&2), Some(&3), Some(&4), Some(&5), Some(&6)]
    );
    assert_eq!(
        deque.try_reserve(1000),
        Err(ReserveError::Alloc(AllocError::exhausted()))
    );
    assert_eq!(deque.usable_capacity(), 5);
    assert_eq!(deque.get(0), Some(&2));
    assert_eq!(deque.make_contiguous(), &[2, 3, 4, 5, 6]);
    assert_eq!(deque.pop_front(), Some(2));
    assert_eq!(deque.pop_front(), Some(3));
    assert!(deque.try_push_back(7).is_ok());
    assert!(deque.try_push_back(8).is_ok());
    assert!(deque.try_push_back(9).is_ok());
    assert_eq!(deque.make_contiguous(), &[4, 5, 6, 7, 8, 9]);
    assert_eq!(deque.pop_front(), Some(4));
    assert_eq!(deque.pop_back(), Some(9));
    drop(deque);
    assert_eq!(arena.try_reset(), Ok(()));
}

#[test]
fn endpoint_push_failures_return_values_and_preserve_the_full_ring() {
    let mut storage = [const { MaybeUninit::uninit() }; 64];
    let mut arena = arena(&mut storage);
    let mut deque = VecDeque::try_with_capacity_in(1, &arena)
        .unwrap_or_else(|_| panic!("initial capacity must fit"));
    assert!(deque.try_push_back(7).is_ok());
    let blocker = arena
        .try_allocate(request(48).exact())
        .unwrap_or_else(|_| panic!("the remaining region must fit the blocker"));

    let back_error = match deque.try_push_back(8) {
        Ok(()) => panic!("back growth must fail"),
        Err(error) => error,
    };
    assert_eq!(back_error.into_value(), 8);
    let front_error = match deque.try_push_front(6) {
        Ok(()) => panic!("front growth must fail"),
        Err(error) => error,
    };
    assert_eq!(front_error.into_value(), 6);
    assert_eq!(deque.len(), 1);
    assert_eq!(deque.get(0), Some(&7));

    drop(deque);
    // SAFETY: The blocker is the unique allocation returned above for this exact request.
    unsafe { arena.release(blocker) };
    assert_eq!(arena.try_reset(), Ok(()));
}

#[test]
fn endpoint_pushes_wrap_head_and_keep_zero_sized_drop_counts() {
    let _guard = DEQUE_ZST_DROPS_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let mut storage = [const { MaybeUninit::uninit() }; 512];
    let arena = arena(&mut storage);
    let mut deque = VecDeque::try_with_capacity_in(4, &arena)
        .unwrap_or_else(|_| panic!("initial capacity must fit"));
    for value in 0..4 {
        assert!(deque.try_push_back(value).is_ok());
    }
    assert_eq!(deque.pop_front(), Some(0));
    assert!(deque.try_push_back(4).is_ok());
    assert_eq!(deque.pop_back(), Some(4));
    assert!(deque.try_push_front(9).is_ok());
    assert_eq!(deque.make_contiguous(), &[9, 1, 2, 3]);

    let initial = DEQUE_ZST_DROPS.load(Ordering::SeqCst);
    let mut zeroes = VecDeque::new_in(&arena);
    assert!(zeroes.try_push_front(DequeZst).is_ok());
    assert!(zeroes.try_push_back(DequeZst).is_ok());
    drop(zeroes.pop_front());
    drop(zeroes);
    assert_eq!(DEQUE_ZST_DROPS.load(Ordering::SeqCst) - initial, 2);
}

#[test]
fn endpoint_pushes_grow_a_full_wrapped_ring_in_logical_order() {
    let mut storage = [const { MaybeUninit::uninit() }; 2048];
    let mut arena = arena(&mut storage);

    let mut back_growth = VecDeque::try_with_capacity_in(4, &arena)
        .unwrap_or_else(|_| panic!("initial capacity must fit"));
    for value in 0..4 {
        assert!(back_growth.try_push_back(value).is_ok());
    }
    assert_eq!(back_growth.pop_front(), Some(0));
    assert_eq!(back_growth.pop_front(), Some(1));
    assert!(back_growth.try_push_back(4).is_ok());
    assert!(back_growth.try_push_back(5).is_ok());
    assert!(back_growth.try_push_back(6).is_ok());
    assert_eq!(back_growth.make_contiguous(), &[2, 3, 4, 5, 6]);

    let mut front_growth = VecDeque::try_with_capacity_in(4, &arena)
        .unwrap_or_else(|_| panic!("initial capacity must fit"));
    for value in 0..4 {
        assert!(front_growth.try_push_back(value).is_ok());
    }
    assert_eq!(front_growth.pop_front(), Some(0));
    assert_eq!(front_growth.pop_front(), Some(1));
    assert!(front_growth.try_push_back(4).is_ok());
    assert!(front_growth.try_push_back(5).is_ok());
    assert!(front_growth.try_push_front(1).is_ok());
    assert_eq!(front_growth.make_contiguous(), &[1, 2, 3, 4, 5]);

    drop(front_growth);
    drop(back_growth);
    assert_eq!(arena.try_reset(), Ok(()));
}

#[test]
fn wrapped_insert_and_remove_shift_the_shorter_side() {
    let mut storage = [const { MaybeUninit::uninit() }; 2048];
    let arena = arena(&mut storage);
    let mut deque = match VecDeque::try_with_capacity_in(10, &arena) {
        Ok(deque) => deque,
        Err(_) => panic!("initial allocation must fit"),
    };
    for value in 0..7 {
        assert!(deque.try_push_back(value).is_ok());
    }
    for expected in 0..4 {
        assert_eq!(deque.pop_front(), Some(expected));
    }
    for value in 7..11 {
        assert!(deque.try_push_back(value).is_ok());
    }
    assert_eq!(deque.usable_capacity(), 10);
    assert!(deque.try_insert(1, 40).is_ok());
    assert_eq!(deque.remove(6), Some(9));
    assert_eq!(deque.remove(0), Some(4));
    assert_eq!(deque.make_contiguous(), &[40, 5, 6, 7, 8, 10]);
}

#[test]
fn indexed_mutations_and_mixed_ended_iteration_keep_order() {
    let mut storage = [const { MaybeUninit::uninit() }; 1024];
    let arena = arena(&mut storage);
    let mut deque = VecDeque::new_in(&arena);
    for value in [10, 20, 30, 40] {
        assert!(deque.try_push_back(value).is_ok());
    }
    assert!(deque.try_insert(2, 25).is_ok());
    assert_eq!(deque.remove(1), Some(20));
    assert_eq!(
        deque.try_insert(99, 90).err().map(|error| error.error()),
        Some(InsertErrorKind::OutOfBounds { index: 99, len: 4 })
    );
    let mut iter = deque.iter();
    assert_eq!(iter.next(), Some(&10));
    assert_eq!(iter.next_back(), Some(&40));
    assert_eq!(iter.next(), Some(&25));
    assert_eq!(iter.next_back(), Some(&30));
    assert!(iter.next().is_none());
    for value in deque.iter_mut() {
        *value += 1;
    }
    assert_eq!(deque.make_contiguous(), &[11, 26, 31, 41]);
}

#[test]
fn front_back_operations_and_zero_sized_drop_are_exact() {
    let _guard = DEQUE_ZST_DROPS_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let mut storage = [const { MaybeUninit::uninit() }; 512];
    let mut arena = arena(&mut storage);
    let mut deque = VecDeque::new_in(&arena);
    assert!(deque.try_push_front(2).is_ok());
    assert!(deque.try_push_front(1).is_ok());
    assert!(deque.try_push_back(3).is_ok());
    assert_eq!(deque.pop_back(), Some(3));
    assert_eq!(deque.pop_front(), Some(1));
    assert_eq!(deque.pop_front(), Some(2));

    let initial = DEQUE_ZST_DROPS.load(Ordering::SeqCst);
    let mut zeroes = VecDeque::new_in(&arena);
    assert_eq!(zeroes.usable_capacity(), usize::MAX);
    assert!(zeroes.try_push_front(DequeZst).is_ok());
    assert!(zeroes.try_push_back(DequeZst).is_ok());
    drop(zeroes.pop_back());
    drop(zeroes);
    assert_eq!(DEQUE_ZST_DROPS.load(Ordering::SeqCst) - initial, 2);
    drop(deque);
    assert_eq!(arena.try_reset(), Ok(()));
}

#[test]
fn linked_list_endpoint_operations_and_mixed_iteration_preserve_order() {
    let mut storage = [const { MaybeUninit::uninit() }; 2048];
    let mut arena = arena(&mut storage);
    let mut list = LinkedList::new_in(&arena);
    assert!(list.is_empty());
    assert_eq!(list.pop_front(), None);
    assert_eq!(list.pop_back(), None);
    assert!(list.try_push_front(2).is_ok());
    assert!(list.try_push_front(1).is_ok());
    assert!(list.try_push_back(3).is_ok());
    assert!(list.try_push_back(4).is_ok());
    assert_eq!(list.len(), 4);
    assert_eq!(list.front(), Some(&1));
    assert_eq!(list.back(), Some(&4));
    if let Some(value) = list.front_mut() {
        *value = 10;
    }
    if let Some(value) = list.back_mut() {
        *value = 40;
    }

    let mut iter = list.iter();
    assert_eq!(iter.len(), 4);
    assert_eq!(iter.next(), Some(&10));
    assert_eq!(iter.next_back(), Some(&40));
    assert_eq!(iter.next(), Some(&2));
    assert_eq!(iter.next_back(), Some(&3));
    assert_eq!(iter.next(), None);
    assert_eq!(iter.next_back(), None);

    let mut iter_mut = list.iter_mut();
    if let Some(value) = iter_mut.next() {
        *value += 1;
    } else {
        panic!("front item must be present");
    }
    if let Some(value) = iter_mut.next_back() {
        *value += 1;
    } else {
        panic!("back item must be present");
    }
    if let Some(value) = iter_mut.next() {
        *value += 1;
    } else {
        panic!("second item must be present");
    }
    if let Some(value) = iter_mut.next_back() {
        *value += 1;
    } else {
        panic!("second-to-last item must be present");
    }
    assert_eq!(iter_mut.next(), None);
    let mut values = list.iter();
    assert_eq!(values.next(), Some(&11));
    assert_eq!(values.next(), Some(&3));
    assert_eq!(values.next(), Some(&4));
    assert_eq!(values.next(), Some(&41));
    assert_eq!(values.next(), None);
    assert_eq!(list.pop_front(), Some(11));
    assert_eq!(list.pop_back(), Some(41));
    list.clear();
    assert!(list.is_empty());
    assert!(list.try_push_back(99).is_ok());
    drop(list);
    assert_eq!(arena.try_reset(), Ok(()));
}

#[test]
fn linked_list_releases_each_exact_over_aligned_node_request() {
    #[repr(align(64))]
    struct Aligned(u64);

    let model = match ModelAllocator::new(ModelConfig {
        region_bytes: 4096,
        max_alignment: 64,
        max_metadata_records: 8,
    }) {
        Ok(model) => model,
        Err(_) => panic!("model allocator must be created"),
    };
    let allocator = match TracingAllocator::new(model, 16) {
        Ok(allocator) => allocator,
        Err(_) => panic!("trace allocator must be created"),
    };
    let mut list = LinkedList::new_in(&allocator);
    for value in 1..=3 {
        assert!(list.try_push_back(Aligned(value)).is_ok());
    }
    assert_eq!(list.pop_front().map(|value| value.0), Some(1));
    drop(list);

    let snapshot = match allocator.try_snapshot() {
        Ok(snapshot) => snapshot,
        Err(_) => panic!("allocation trace must be available"),
    };
    let allocations = snapshot
        .events
        .iter()
        .filter_map(|event| match event {
            TraceEvent::Allocate {
                request, result, ..
            } if result.is_ok() => Some(*request),
            _ => None,
        })
        .collect::<Vec<_>>();
    let releases = snapshot
        .events
        .iter()
        .filter_map(|event| match event {
            TraceEvent::Release { request, .. } => Some(*request),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(allocations.len(), 3);
    assert!(
        allocations
            .iter()
            .all(|request| request.layout().align() == 64)
    );
    assert_eq!(allocations, releases);
}

#[test]
fn linked_list_u64_nodes_keep_only_their_value_and_links() {
    let model = ModelAllocator::new(ModelConfig {
        region_bytes: 4096,
        max_alignment: 8,
        max_metadata_records: 8,
    })
    .unwrap_or_else(|_| panic!("model allocator must be created"));
    let allocator = TracingAllocator::new(model, 16)
        .unwrap_or_else(|_| panic!("trace allocator must be created"));
    let mut list = LinkedList::new_in(&allocator);
    assert!(list.try_push_back(11_u64).is_ok());
    assert!(list.try_push_back(22_u64).is_ok());
    drop(list);

    let snapshot = allocator
        .try_snapshot()
        .unwrap_or_else(|_| panic!("allocation trace must be available"));
    let node_requests = snapshot
        .events
        .iter()
        .filter_map(|event| match event {
            TraceEvent::Allocate {
                request, result, ..
            } if result.is_ok() => Some(*request),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(node_requests.len(), 2);
    assert!(
        node_requests
            .iter()
            .all(|request| { request.layout().size() == 24 && request.layout().align() == 8 })
    );
}

#[test]
fn linked_list_zero_sized_values_keep_independent_drop_ownership() {
    let initial = LINKED_LIST_ZST_DROPS.load(Ordering::SeqCst);
    let mut storage = [const { MaybeUninit::uninit() }; 1024];
    let mut arena = arena(&mut storage);
    let mut list = LinkedList::new_in(&arena);
    assert!(list.try_push_front(LinkedListZst).is_ok());
    assert!(list.try_push_back(LinkedListZst).is_ok());
    assert!(list.try_push_back(LinkedListZst).is_ok());
    drop(list.pop_front());
    list.clear();
    assert_eq!(LINKED_LIST_ZST_DROPS.load(Ordering::SeqCst) - initial, 3);
    drop(list);
    assert_eq!(arena.try_reset(), Ok(()));
}

#[test]
fn linked_list_allocation_failure_returns_value_and_preserves_list() {
    let mut storage = [const { MaybeUninit::uninit() }; 1024];
    let allocator = FaultInjectingAllocator::new(arena(&mut storage), NonZeroUsize::new(1));
    let mut list = LinkedList::new_in(&allocator);
    let error = match list.try_push_back(17) {
        Ok(()) => panic!("the selected allocation must fail"),
        Err(error) => error,
    };
    assert_eq!(error.error(), ReserveError::Alloc(AllocError::exhausted()));
    assert_eq!(error.into_value(), 17);
    assert!(list.is_empty());
    assert!(list.try_push_front(23).is_ok());
    assert_eq!(list.front(), Some(&23));
    drop(list);
    let mut arena = allocator.into_inner();
    assert_eq!(arena.try_reset(), Ok(()));
}

#[test]
fn linked_list_drop_guard_releases_node_when_value_drop_panics() {
    let mut storage = [const { MaybeUninit::uninit() }; 2048];
    let mut arena = arena(&mut storage);
    let drops = Cell::new(0);
    let mut list = LinkedList::new_in(&arena);
    for id in 1..=3 {
        assert!(list.try_push_back(PanicDrop { id, drops: &drops }).is_ok());
    }

    let outcome = catch_unwind(AssertUnwindSafe(|| list.clear()));
    assert!(outcome.is_err());
    assert_eq!(drops.get(), 1);
    assert_eq!(list.len(), 2);
    let mut iter = list.iter();
    assert_eq!(iter.next().map(|value| value.id), Some(1));
    assert_eq!(iter.next_back().map(|value| value.id), Some(2));
    assert!(iter.next().is_none());
    drop(list);
    assert_eq!(drops.get(), 3);
    assert_eq!(arena.try_reset(), Ok(()));
}

#[test]
fn linked_list_clone_uses_destination_domain_and_cleans_partial_clone() {
    let mut source_storage = [const { MaybeUninit::uninit() }; 2048];
    let mut source_arena = arena(&mut source_storage);
    let mut source = LinkedList::new_in(&source_arena);
    for value in [1, 2, 3] {
        assert!(source.try_push_back(value).is_ok());
    }

    let mut destination_storage = [const { MaybeUninit::uninit() }; 2048];
    let destination_allocator =
        FaultInjectingAllocator::new(arena(&mut destination_storage), NonZeroUsize::new(2));
    match source.try_clone_in(&destination_allocator) {
        Ok(_) => panic!("the selected clone allocation must fail"),
        Err(error) => assert_eq!(error, ReserveError::Alloc(AllocError::exhausted())),
    }
    assert!(source.iter().copied().eq([1, 2, 3]));
    let mut destination_arena = destination_allocator.into_inner();
    assert_eq!(destination_arena.try_reset(), Ok(()));
    drop(source);
    assert_eq!(source_arena.try_reset(), Ok(()));
}
