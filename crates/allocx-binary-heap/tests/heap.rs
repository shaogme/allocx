use core::{alloc::Layout, cell::Cell, cmp::Ordering, mem::MaybeUninit};
use std::{
    collections::BinaryHeap as StdBinaryHeap,
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
};

use allocx_arena::{Arena, Bump};
use allocx_binary_heap::BinaryHeap;
use allocx_buffer::BufferSource;
use allocx_core::{AllocError, AllocRequest, Allocate, Release, ReserveError};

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
fn push_pop_duplicates_and_sorted_conversion_follow_max_heap_order() {
    let mut storage = [const { MaybeUninit::uninit() }; 2048];
    let mut arena = arena(&mut storage);
    let mut heap = BinaryHeap::new_in(&arena);
    for value in [4, 9, 1, 9, 7, 2, 8] {
        assert!(heap.try_push(value).is_ok());
    }
    assert_eq!(heap.peek(), Some(&9));
    assert_eq!(heap.pop(), Some(9));
    assert_eq!(heap.pop(), Some(9));
    assert_eq!(heap.peek(), Some(&8));
    let sorted = heap.into_sorted_vec();
    assert_eq!(sorted.as_slice(), &[1, 2, 4, 7, 8]);
    drop(sorted);
    assert_eq!(arena.try_reset(), Ok(()));
}

#[test]
fn allocation_failure_returns_the_new_value_and_preserves_the_heap() {
    let mut storage = [const { MaybeUninit::uninit() }; 64];
    let mut arena = arena(&mut storage);
    let mut heap = match BinaryHeap::try_with_capacity_in(1, &arena) {
        Ok(heap) => heap,
        Err(_) => panic!("initial capacity must fit"),
    };
    assert!(heap.try_push(7).is_ok());
    let blocker = match arena.try_allocate(request(48)) {
        Ok(blocker) => blocker,
        Err(_) => panic!("remaining arena space must fit the blocker"),
    };
    let error = match heap.try_push(11) {
        Ok(()) => panic!("heap growth must fail while the arena is occupied"),
        Err(error) => error,
    };
    assert_eq!(error.error(), ReserveError::Alloc(AllocError::exhausted()));
    assert_eq!(error.into_value(), 11);
    assert_eq!(heap.len(), 1);
    assert_eq!(heap.peek(), Some(&7));
    drop(heap);
    // SAFETY: The blocker is the unique allocation returned for this exact request.
    unsafe { arena.release(blocker, request(48)) };
    assert_eq!(arena.try_reset(), Ok(()));
}

#[derive(Clone, Debug)]
struct CompareProbe {
    value: i32,
    panic_after: Rc<Cell<Option<usize>>>,
}

impl PartialEq for CompareProbe {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for CompareProbe {}

impl PartialOrd for CompareProbe {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for CompareProbe {
    fn cmp(&self, other: &Self) -> Ordering {
        if let Some(remaining) = self.panic_after.get() {
            if remaining == 0 {
                self.panic_after.set(None);
                panic!("comparison probe panic");
            }
            self.panic_after.set(Some(remaining - 1));
        }
        self.value.cmp(&other.value)
    }
}

#[test]
fn comparison_panics_leave_heap_items_in_a_valid_order() {
    let mut storage = [const { MaybeUninit::uninit() }; 2048];
    let arena = arena(&mut storage);
    let panic_after = Rc::new(Cell::new(None));
    let mut heap = BinaryHeap::try_with_capacity_in(4, &arena)
        .unwrap_or_else(|_| panic!("initial capacity must fit"));
    for value in [3, 7, 5, 1] {
        assert!(
            heap.try_push(CompareProbe {
                value,
                panic_after: Rc::clone(&panic_after),
            })
            .is_ok()
        );
    }
    panic_after.set(Some(1));
    let push = catch_unwind(AssertUnwindSafe(|| {
        let _ = heap.try_push(CompareProbe {
            value: 20,
            panic_after: Rc::clone(&panic_after),
        });
    }));
    assert!(push.is_err());
    assert_eq!(heap.len(), 4);
    assert_eq!(heap.peek().map(|value| value.value), Some(7));

    panic_after.set(Some(1));
    let pop = catch_unwind(AssertUnwindSafe(|| heap.pop()));
    assert!(pop.is_err());
    assert_eq!(heap.len(), 4);
    assert_eq!(heap.peek().map(|value| value.value), Some(7));
    let sorted = heap.into_sorted_vec();
    assert_eq!(sorted.get(0).map(|value| value.value), Some(1));
    assert_eq!(sorted.get(1).map(|value| value.value), Some(3));
    assert_eq!(sorted.get(2).map(|value| value.value), Some(5));
    assert_eq!(sorted.get(3).map(|value| value.value), Some(7));
}

#[test]
fn deep_pop_comparison_panic_leaves_precomputed_path_uncommitted() {
    let mut storage = [const { MaybeUninit::uninit() }; 4096];
    let arena = arena(&mut storage);
    let panic_after = Rc::new(Cell::new(None));
    let mut heap = BinaryHeap::try_with_capacity_in(32, &arena)
        .unwrap_or_else(|_| panic!("initial capacity must fit"));
    let input = [
        100, 90, 80, 70, 60, 75, 50, 50, 45, 40, 35, 30, 25, 20, 10, 20, 15, 14, 13, 12, 11, 10, 9,
        8, 7, 6, 5, 4, 3, 2, 1, 20,
    ];
    let mut expected = StdBinaryHeap::new();
    for value in input {
        assert!(
            heap.try_push(CompareProbe {
                value,
                panic_after: Rc::clone(&panic_after),
            })
            .is_ok()
        );
        expected.push(value);
    }

    panic_after.set(Some(6));
    let pop = catch_unwind(AssertUnwindSafe(|| heap.pop()));
    assert!(pop.is_err());
    assert_eq!(heap.len(), 32);
    assert_eq!(heap.peek().map(|value| value.value), Some(100));

    let sorted = heap.into_sorted_vec();
    assert!(
        sorted
            .iter()
            .map(|value| value.value)
            .eq(expected.into_sorted_vec())
    );
}

#[test]
fn pop_preserves_max_heap_order_for_a_large_mixed_input() {
    let mut storage = [const { MaybeUninit::uninit() }; 32768];
    let arena = arena(&mut storage);
    let mut heap = BinaryHeap::try_with_capacity_in(1024, &arena)
        .unwrap_or_else(|_| panic!("initial capacity must fit"));
    let mut expected = StdBinaryHeap::new();
    let mut state = 0x4a6f_7921_u32;
    for _ in 0..1024 {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let value = (state >> 8) as i32;
        assert!(heap.try_push(value).is_ok());
        expected.push(value);
    }

    while let Some(value) = expected.pop() {
        assert_eq!(heap.pop(), Some(value));
    }
    assert!(heap.is_empty());
    assert_eq!(heap.pop(), None);
}

#[test]
fn empty_heap_storage_and_clone_do_not_require_ordering() {
    #[derive(Clone)]
    struct CloneOnly;

    let mut storage = [const { MaybeUninit::uninit() }; 128];
    let arena = arena(&mut storage);
    let heap = BinaryHeap::<CloneOnly, _>::new_in(&arena);
    let clone = match heap.try_clone_in(&arena) {
        Ok(clone) => clone,
        Err(_) => panic!("an empty heap clone must not allocate"),
    };
    assert!(heap.is_empty());
    assert_eq!(clone.iter().count(), 0);
}

#[test]
fn streaming_extension_commits_each_push_before_the_next_comparison() {
    let mut storage = [const { MaybeUninit::uninit() }; 2048];
    let allocator = arena(&mut storage);
    let panic_after = Rc::new(Cell::new(None));
    let make = |value| CompareProbe {
        value,
        panic_after: Rc::clone(&panic_after),
    };
    let original = CompareProbe {
        value: 4,
        panic_after: Rc::new(Cell::new(None)),
    };
    let Ok(mut heap) = BinaryHeap::try_from_iter_in([original], &allocator) else {
        panic!("initial heap");
    };
    let mut input = [4, 7, 1].into_iter().map(make);
    panic_after.set(Some(1));
    assert!(catch_unwind(AssertUnwindSafe(|| heap.try_extend(&mut input))).is_err());
    assert_eq!(heap.len(), 2);
    assert_eq!(input.len(), 1);
    heap.try_extend(&mut input).expect("remaining item");
    let first = heap.pop().expect("first maximum");
    let second = heap.pop().expect("second maximum");
    assert_eq!((first.value, second.value), (4, 4));
    assert!(!Rc::ptr_eq(&first.panic_after, &second.panic_after));
    assert_eq!(heap.pop().map(|v| v.value), Some(1));
    assert!(heap.is_empty());
}
