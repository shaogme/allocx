use core::{
    alloc::Layout,
    iter::from_fn,
    mem::{MaybeUninit, forget, size_of},
};
use std::{
    cell::Cell,
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
    vec::Vec as StdVec,
};

use allocx_arena::{Arena, ArenaResetError, Bump};
use allocx_buffer::BufferSource;
use allocx_core::{AllocError, AllocRequest, Allocate, Release, ReserveError, TryMapIn};
use allocx_testkit::{GrantFault, GrantRecorder, InspectStatsExt, ModelAllocator, ModelConfig};
use allocx_vec::{InsertErrorKind, MapBuildError, ReservePolicy, Vec};

#[cfg(feature = "serde")]
use allocx_vec::VecDeserializeSeed;

#[cfg(feature = "serde")]
use serde::de::{
    DeserializeSeed,
    value::{Error as ValueError, SeqDeserializer, U32Deserializer},
};

#[cfg(feature = "serde")]
use serde_test::{Token, assert_ser_tokens};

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

fn arena(storage: &mut [MaybeUninit<u8>]) -> Arena<BufferSource<'_>> {
    let capacity = storage.len();
    match Arena::try_new_in(BufferSource::new(storage), request(capacity, 1), Bump) {
        Ok(arena) => arena,
        Err(_) => panic!("the test buffer must create an arena"),
    }
}

#[test]
fn growth_insert_remove_clone_iteration_and_shrink_work_with_a_borrowed_arena() {
    let mut storage = [const { MaybeUninit::uninit() }; 2048];
    let mut arena = arena(&mut storage);
    let mut values = match Vec::try_with_capacity_in(1, &arena) {
        Ok(values) => values,
        Err(_) => panic!("initial allocation must fit"),
    };
    assert!(values.try_push(10).is_ok());
    assert!(values.try_push(30).is_ok());
    assert!(values.try_insert(1, 20).is_ok());
    assert_eq!(values.as_slice(), &[10, 20, 30]);
    assert_eq!(values.try_remove(1), Some(20));
    assert_eq!(values.as_slice(), &[10, 30]);
    assert_eq!(values.try_remove(10), None);
    let error = match values.try_insert(3, 40) {
        Ok(()) => panic!("an index beyond len must be rejected"),
        Err(error) => error,
    };
    assert_eq!(
        error.error(),
        InsertErrorKind::OutOfBounds { index: 3, len: 2 }
    );
    assert_eq!(error.into_value(), 40);
    assert_eq!(values.as_slice(), &[10, 30]);
    assert_eq!(values.first(), Some(&10));
    assert_eq!(values.last(), Some(&30));

    let clone = match values.try_clone_in(&arena) {
        Ok(clone) => clone,
        Err(_) => panic!("the clone must fit"),
    };
    assert_eq!(clone.as_slice(), values.as_slice());
    assert!(values.try_shrink_exact().is_ok());
    assert_eq!(values.usable_capacity(), values.len());

    let mut iterator = values.into_iter();
    assert_eq!(iterator.next(), Some(10));
    assert_eq!(iterator.next_back(), Some(30));
    assert_eq!(iterator.next(), None);
    drop(iterator);
    drop(clone);
    assert_eq!(arena.try_reset(), Ok(()));
}

#[test]
fn slice_append_and_insert_copy_once_and_support_zero_sized_values() {
    let mut storage = [const { MaybeUninit::uninit() }; 512];
    let arena = arena(&mut storage);
    let mut values = Vec::try_with_capacity_in(2, &arena)
        .unwrap_or_else(|_| panic!("initial capacity must fit"));
    assert!(values.try_push(1).is_ok());
    assert!(values.try_push(4).is_ok());
    assert!(values.try_extend_from_slice(&[2, 3]).is_ok());
    assert!(values.try_insert_from_slice(1, &[7, 8]).is_ok());
    assert_eq!(values.as_slice(), &[1, 7, 8, 4, 2, 3]);
    assert!(values.try_insert_from_slice(2, &[]).is_ok());
    assert_eq!(values.as_slice(), &[1, 7, 8, 4, 2, 3]);

    let mut zeroes = Vec::<(), _>::new_in(&arena);
    assert!(zeroes.try_extend_from_slice(&[(), (), ()]).is_ok());
    assert!(zeroes.try_insert_from_slice(1, &[(), ()]).is_ok());
    assert_eq!(zeroes.len(), 5);
}

#[test]
fn slice_append_and_insert_reserve_failures_leave_the_vector_unchanged() {
    let mut storage = [const { MaybeUninit::uninit() }; 64];
    let arena = arena(&mut storage);
    let mut values = Vec::try_with_capacity_in(2, &arena)
        .unwrap_or_else(|_| panic!("initial capacity must fit"));
    assert!(values.try_push(4_u32).is_ok());
    assert!(values.try_push(8_u32).is_ok());
    let blocker = arena
        .try_allocate(request(48, 1).exact())
        .unwrap_or_else(|_| panic!("the remaining region must fit the blocker"));

    assert_eq!(
        values.try_extend_from_slice(&[12, 16]),
        Err(ReserveError::Alloc(AllocError::exhausted()))
    );
    assert_eq!(
        values.try_insert_from_slice(1, &[20, 24]),
        Err(InsertErrorKind::Reserve(ReserveError::Alloc(
            AllocError::exhausted()
        )))
    );
    assert_eq!(values.as_slice(), &[4, 8]);
    assert_eq!(values.usable_capacity(), 2);
    // SAFETY: The blocker is the unique allocation returned above for this exact request.
    unsafe { arena.release(blocker) };
}

#[test]
fn allocation_failures_preserve_elements_and_return_uninserted_values() {
    let mut storage = [const { MaybeUninit::uninit() }; 64];
    let arena = arena(&mut storage);
    let mut values = match Vec::try_with_capacity_in(2, &arena) {
        Ok(values) => values,
        Err(_) => panic!("initial allocation must fit"),
    };
    assert!(values.try_push(4_u32).is_ok());
    assert!(values.try_push(8_u32).is_ok());
    assert_eq!(
        values.try_reserve_with(100, ReservePolicy::exact()),
        Err(ReserveError::Alloc(AllocError::exhausted()))
    );
    assert_eq!(values.as_slice(), &[4, 8]);
    assert_eq!(values.usable_capacity(), 2);

    let blocker = match arena.try_allocate(request(48, 1).exact()) {
        Ok(blocker) => blocker,
        Err(_) => panic!("the remaining region must fit the blocker"),
    };
    let error = match values.try_push(12) {
        Ok(()) => panic!("growth must fail after the region is occupied"),
        Err(error) => error,
    };
    assert_eq!(error.error(), ReserveError::Alloc(AllocError::exhausted()));
    assert_eq!(error.into_value(), 12);
    assert_eq!(values.as_slice(), &[4, 8]);
    // SAFETY: The blocker is the unique allocation returned above for this exact request.
    unsafe { arena.release(blocker) };
}

#[test]
fn failed_shrink_keeps_the_old_buffer_and_contents() {
    #[repr(align(16))]
    struct AlignedStorage([MaybeUninit<u8>; 64]);

    let mut storage = AlignedStorage([const { MaybeUninit::uninit() }; 64]);
    let arena = arena(&mut storage.0);
    let mut values = match Vec::try_with_capacity_in(2, &arena) {
        Ok(values) => values,
        Err(_) => panic!("initial allocation must fit"),
    };
    assert!(values.try_push(7_u32).is_ok());
    let blocker = match arena.try_allocate(request(56, 1).exact()) {
        Ok(blocker) => blocker,
        Err(_) => panic!("the remaining region must fit the blocker"),
    };
    assert_eq!(
        values.try_shrink_exact(),
        Err(ReserveError::Alloc(AllocError::exhausted()))
    );
    assert_eq!(values.usable_capacity(), 2);
    assert_eq!(values.as_slice(), &[7]);
    // SAFETY: The blocker is the unique allocation returned above for this exact request.
    unsafe { arena.release(blocker) };
}

#[test]
fn vector_uses_non_arena_release_implementations_and_retires_exact_bytes() {
    let allocator = match ModelAllocator::new(ModelConfig {
        region_bytes: 512,
        max_alignment: 64,
        max_metadata_records: 8,
    }) {
        Ok(allocator) => allocator,
        Err(_) => panic!("the model allocator must be created"),
    };
    let mut values = Vec::new_in(&allocator);
    assert!(values.try_push(11_u64).is_ok());
    assert!(values.try_push(22_u64).is_ok());
    assert_eq!(values.allocator().inspect_stats().live_blocks(), Some(1));
    assert_eq!(
        values.allocator().inspect_stats().live_requested_bytes(),
        Some(32)
    );
    drop(values);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
    assert_eq!(allocator.inspect_stats().live_requested_bytes(), Some(0));
}

static ZST_DROPS: AtomicUsize = AtomicUsize::new(0);

struct Zst;

impl Drop for Zst {
    fn drop(&mut self) {
        ZST_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn zero_sized_values_keep_logical_capacity_and_drop_each_owner_once() {
    let mut storage = [const { MaybeUninit::uninit() }; 128];
    let mut arena = arena(&mut storage);
    let start = ZST_DROPS.load(Ordering::SeqCst);
    let mut values = Vec::new_in(&arena);
    assert_eq!(values.usable_capacity(), usize::MAX);
    assert!(values.try_push(Zst).is_ok());
    assert!(values.try_push(Zst).is_ok());
    assert!(values.try_push(Zst).is_ok());
    assert_eq!(values.len(), 3);
    drop(values.try_remove(1));
    values.clear();
    assert_eq!(ZST_DROPS.load(Ordering::SeqCst) - start, 3);
    drop(values);
    assert_eq!(arena.try_reset(), Ok(()));
}

#[test]
fn forgotten_vector_owner_keeps_arena_reset_blocked() {
    let mut storage = [const { MaybeUninit::uninit() }; 256];
    let mut arena = arena(&mut storage);
    let mut values = Vec::new_in(&arena);
    assert!(values.try_push(5_u32).is_ok());
    forget(values);
    assert_eq!(
        arena.try_reset(),
        Err(ArenaResetError::OutstandingAllocations)
    );
}

#[repr(align(64))]
struct AlignedValue(u64);

#[test]
fn vector_honors_element_alignment_and_rejects_capacity_overflow() {
    let mut storage = [const { MaybeUninit::uninit() }; 512];
    let mut arena = arena(&mut storage);
    let mut values = Vec::<AlignedValue, _>::new_in(&arena);
    assert!(values.try_push(AlignedValue(29)).is_ok());
    assert_eq!(values.as_slice().as_ptr().align_offset(64), 0);
    assert_eq!(values.get(0).map(|value| value.0), Some(29));
    drop(values);

    let mut empty = Vec::<u8, _>::new_in(&arena);
    assert_eq!(
        empty.try_reserve(usize::MAX),
        Err(ReserveError::CapacityOverflow)
    );
    assert_eq!(empty.len(), 0);
    assert_eq!(empty.usable_capacity(), 0);
    drop(empty);
    assert_eq!(arena.try_reset(), Ok(()));
}

struct CloneProbe {
    clones: Rc<Cell<usize>>,
    drops: Rc<Cell<usize>>,
    panic_at: usize,
}

impl Clone for CloneProbe {
    fn clone(&self) -> Self {
        let next = self.clones.get() + 1;
        self.clones.set(next);
        if next == self.panic_at {
            panic!("clone probe panic");
        }
        Self {
            clones: Rc::clone(&self.clones),
            drops: Rc::clone(&self.drops),
            panic_at: self.panic_at,
        }
    }
}

impl Drop for CloneProbe {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

#[test]
fn clone_unwind_drops_the_initialized_clone_prefix_and_keeps_the_source() {
    let mut storage = [const { MaybeUninit::uninit() }; 1024];
    let arena = arena(&mut storage);
    let clones = Rc::new(Cell::new(0));
    let drops = Rc::new(Cell::new(0));
    let mut values = Vec::new_in(&arena);
    for _ in 0..2 {
        assert!(
            values
                .try_push(CloneProbe {
                    clones: Rc::clone(&clones),
                    drops: Rc::clone(&drops),
                    panic_at: 2,
                })
                .is_ok()
        );
    }
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let _ = values.try_clone_in(&arena);
    }));
    assert!(outcome.is_err());
    assert_eq!(values.len(), 2);
    assert_eq!(drops.get(), 1);
    drop(values);
    assert_eq!(drops.get(), 3);
}

#[test]
fn vector_dereferences_to_a_mutable_slice_and_clones_in_its_allocator_domain() {
    let mut storage = [const { MaybeUninit::uninit() }; 512];
    let arena = arena(&mut storage);
    let mut values = Vec::new_in(&arena);
    assert!(values.try_push(3_u32).is_ok());
    assert!(values.try_push(1_u32).is_ok());
    assert!(values.try_push(2_u32).is_ok());

    fn sum(values: &[u32]) -> u32 {
        values.iter().copied().sum()
    }

    fn reverse(values: &mut [u32]) {
        values.reverse();
    }

    assert_eq!(sum(&values), 6);
    values.sort_unstable();
    values[1] = 4;
    reverse(&mut values);
    assert_eq!(&*values, &[3, 4, 1]);

    let clone = match values.try_clone() {
        Ok(clone) => clone,
        Err(_) => panic!("the same-domain clone must fit"),
    };
    assert_eq!(&*clone, &*values);
}

#[test]
fn iterator_construction_recovers_initial_and_growth_failures() {
    let mut initial_storage = [const { MaybeUninit::uninit() }; 8];
    let initial_arena = arena(&mut initial_storage);
    let initial_error = match Vec::try_from_iter_in([10_u32, 20], &initial_arena) {
        Ok(_) => panic!("the initial reserve must not fit"),
        Err(error) => error,
    };
    let mut initial_parts = initial_error.into_parts();
    assert!(initial_parts.partial.is_empty());
    assert_eq!(initial_parts.failed, None);
    assert_eq!(initial_parts.remaining.next(), Some(10));
    assert_eq!(initial_parts.remaining.next(), Some(20));
    drop(initial_parts);

    let mut growth_storage = [const { MaybeUninit::uninit() }; 24];
    let mut growth_arena = arena(&mut growth_storage);
    let mut next = 0_u32;
    let input = from_fn(|| {
        if next == 6 {
            None
        } else {
            let value = next;
            next += 1;
            Some(value)
        }
    });
    let growth_error = match Vec::try_from_iter_in(input, &growth_arena) {
        Ok(_) => panic!("growth beyond the arena must fail"),
        Err(error) => error,
    };
    let mut growth_parts = growth_error.into_parts();
    assert_eq!(growth_parts.partial.as_slice(), &[0, 1, 2, 3]);
    assert_eq!(growth_parts.failed, Some(4));
    assert_eq!(growth_parts.remaining.next(), Some(5));
    assert_eq!(growth_parts.remaining.next(), None);
    drop(growth_parts);
    assert_eq!(growth_arena.try_reset(), Ok(()));
}

#[cfg(feature = "serde")]
#[test]
fn serde_sequence_serialization_and_allocator_seed_work_without_container_traits() {
    let mut storage = [const { MaybeUninit::uninit() }; 512];
    let arena = arena(&mut storage);
    let values = match Vec::try_from_iter_in([7_u32, 9], &arena) {
        Ok(values) => values,
        Err(_) => panic!("the sequence must fit"),
    };
    let tokens = [
        Token::Seq { len: Some(2) },
        Token::U32(7),
        Token::U32(9),
        Token::SeqEnd,
    ];
    assert_ser_tokens(&values, &tokens);

    let deserializer = SeqDeserializer::<_, ValueError>::new(
        [
            U32Deserializer::<ValueError>::new(7),
            U32Deserializer::<ValueError>::new(9),
        ]
        .into_iter(),
    );
    let restored = match VecDeserializeSeed::<u32, _>::new(&arena).deserialize(deserializer) {
        Ok(values) => values,
        Err(_) => panic!("the sequence seed must deserialize"),
    };
    assert_eq!(restored.as_slice(), &[7, 9]);
}

#[cfg(feature = "serde")]
#[test]
fn serde_sequence_seed_maps_allocation_failure_and_releases_partial_storage() {
    let mut storage = [const { MaybeUninit::uninit() }; 8];
    let mut arena = arena(&mut storage);
    let input = SeqDeserializer::<_, ValueError>::new(
        [
            U32Deserializer::<ValueError>::new(7),
            U32Deserializer::<ValueError>::new(9),
        ]
        .into_iter(),
    );
    let result = VecDeserializeSeed::<u32, _>::new(&arena).deserialize(input);
    assert!(result.is_err());
    drop(result);
    assert_eq!(arena.try_reset(), Ok(()));
}

// Borrow the flag: an untouched element can be skipped during unwinding,
// so the test probe must not own a resource that would then leak.
struct DropProbe<'a> {
    should_panic: &'a Cell<bool>,
}

impl Drop for DropProbe<'_> {
    fn drop(&mut self) {
        if self.should_panic.replace(false) {
            panic!("drop probe panic");
        }
    }
}

#[test]
fn panicking_element_drop_still_releases_the_backing_block() {
    let mut storage = [const { MaybeUninit::uninit() }; 512];
    let mut arena = arena(&mut storage);
    let should_panic = Cell::new(true);
    let mut values = Vec::new_in(&arena);
    for _ in 0..2 {
        assert!(
            values
                .try_push(DropProbe {
                    should_panic: &should_panic,
                })
                .is_ok()
        );
    }
    let outcome = catch_unwind(AssertUnwindSafe(|| drop(values)));
    assert!(outcome.is_err());
    assert!(!should_panic.get());
    assert_eq!(arena.try_reset(), Ok(()));
}

struct DropCounter {
    drops: Rc<Cell<usize>>,
}

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

#[test]
fn owning_iterator_drops_unconsumed_elements_before_releasing_its_block() {
    let mut storage = [const { MaybeUninit::uninit() }; 512];
    let mut arena = arena(&mut storage);
    let drops = Rc::new(Cell::new(0));
    let mut values = Vec::new_in(&arena);
    for _ in 0..3 {
        assert!(
            values
                .try_push(DropCounter {
                    drops: Rc::clone(&drops),
                })
                .is_ok()
        );
    }
    let mut iterator = values.into_iter();
    let first = iterator.next();
    assert!(first.is_some());
    drop(first);
    drop(iterator);
    assert_eq!(drops.get(), 3);
    assert_eq!(arena.try_reset(), Ok(()));
}

#[test]
fn panicking_owning_iterator_drop_still_releases_its_block() {
    let mut storage = [const { MaybeUninit::uninit() }; 512];
    let mut arena = arena(&mut storage);
    let should_panic = Cell::new(true);
    let mut values = Vec::new_in(&arena);
    for _ in 0..2 {
        assert!(
            values
                .try_push(DropProbe {
                    should_panic: &should_panic,
                })
                .is_ok()
        );
    }
    let iterator = values.into_iter();
    let outcome = catch_unwind(AssertUnwindSafe(|| drop(iterator)));
    assert!(outcome.is_err());
    assert!(!should_panic.get());
    assert_eq!(arena.try_reset(), Ok(()));
}

#[cfg(feature = "panic-api")]
#[test]
fn extending_a_borrowed_vector_commits_the_fitting_prefix_before_panicking() {
    let mut storage = [const { MaybeUninit::uninit() }; 4];
    let allocator = arena(&mut storage);
    let mut values = Vec::try_with_capacity_in(4, &allocator).expect("initial storage");
    let mut input = 0_u8..6;
    assert!(catch_unwind(AssertUnwindSafe(|| values.extend(&mut input))).is_err());
    assert_eq!(values.as_slice(), [0, 1, 2, 3]);
    assert_eq!(input.next(), Some(5));
}

struct MapStep<'a> {
    index: usize,
    drops: &'a Cell<usize>,
}

impl Drop for MapStep<'_> {
    fn drop(&mut self) {
        self.drops.set(10 * self.drops.get() + self.index + 1);
    }
}

#[test]
fn every_map_failure_retires_only_the_written_prefix_in_reverse() {
    let mut storage = [const { MaybeUninit::uninit() }; 1024];
    let a = arena(&mut storage);
    let target = ModelAllocator::new(ModelConfig {
        region_bytes: 512,
        max_alignment: 64,
        max_metadata_records: 8,
    })
    .unwrap_or_else(|_| panic!("target"));
    let originals = Cell::new(0);
    let copies = Cell::new(0);
    let mut source = Vec::new_in(&a);
    for index in 0..4 {
        assert!(
            source
                .try_push(MapStep {
                    index,
                    drops: &originals
                })
                .is_ok()
        );
    }
    for (fail, expected) in [0, 1, 21, 321].into_iter().enumerate() {
        for unwind in [false, true] {
            let calls = Cell::new(0);
            copies.set(0);
            let result = catch_unwind(AssertUnwindSafe(|| {
                source.try_map_with_policy_in(&target, ReservePolicy::known(), |item| {
                    calls.set(calls.get() + 1);
                    if item.index == fail {
                        assert!(!unwind);
                        return Err(fail);
                    }
                    Ok(MapStep {
                        index: item.index,
                        drops: &copies,
                    })
                })
            }));
            if unwind {
                assert!(result.is_err());
            } else {
                assert!(
                    matches!(result,Ok(Err(MapBuildError::Element{index,cause})) if index==fail && cause==fail)
                );
            }
            assert_eq!(calls.get(), fail + 1);
            assert_eq!(copies.get(), expected);
            assert_eq!(target.inspect_stats().live_blocks(), Some(0));
            assert_eq!(source[fail].index, fail);
            assert_eq!(originals.get(), 0);
        }
    }
    drop(source);
    assert_eq!(originals.get(), 4321);
}

#[test]
fn mapping_uses_target_layout_and_pre_reservation_before_any_callback() {
    #[repr(align(64))]
    struct Aligned(u8);
    struct Source(u8);

    let config = ModelConfig {
        region_bytes: 1024,
        max_alignment: 64,
        max_metadata_records: 8,
    };
    let source_domain =
        GrantRecorder::<_, 2>::new(ModelAllocator::new(config).expect("valid model"));
    let target = GrantRecorder::<_, 2>::new(ModelAllocator::new(config).expect("valid model"));
    let mut source = Vec::try_with_capacity_in(32, &source_domain).expect("source capacity fits");
    for n in [1, 2, 3] {
        assert!(source.try_push(Source(n)).is_ok());
    }
    let request = source.allocation_request();
    let calls = Cell::new(0);
    target.inject(GrantFault::Refuse(AllocError::exhausted()));
    let rejected = source.try_map_in(&target, |value| {
        calls.set(calls.get() + 1);
        Ok::<_, ()>(Aligned(value.0))
    });
    assert!(matches!(
        rejected,
        Err(MapBuildError::Reserve(ReserveError::Alloc(error))) if error == AllocError::exhausted()
    ));
    assert_eq!(calls.get(), 0);
    assert_eq!(target.generation(), 0);
    assert_eq!(target.live(), 0);

    let mapped =
        TryMapIn::try_map_with_policy_in(&source, &target, ReservePolicy::exact(), |value| {
            calls.set(calls.get() + 1);
            Ok::<_, ()>(Aligned(value.0))
        })
        .expect("mapping succeeds");
    assert_eq!(calls.get(), 3);
    assert_eq!(target.generation(), 1);
    assert_eq!(target.resizes(), 0);
    assert_eq!(target.live(), 1);
    assert_eq!(
        *mapped
            .allocation_request()
            .expect("nonempty destination ticket")
            .layout(),
        Layout::array::<Aligned>(3).expect("three aligned values")
    );
    assert_eq!(mapped.requested_bytes(), 3 * size_of::<Aligned>());
    assert_eq!(mapped.granted_bytes(), mapped.requested_bytes());
    assert_eq!(mapped.iter().map(|v| v.0).sum::<u8>(), 6);
    assert_eq!(source.allocation_request(), request);
    drop(mapped);
    assert_eq!(target.live(), 0);
    assert_eq!(target.mismatches(), 0);
    drop(source);
    assert_eq!(source_domain.live(), 0);
    assert_eq!(source_domain.mismatches(), 0);
}

#[test]
fn zero_length_and_zero_sized_mapping_are_logical_operations() {
    static DROPS: AtomicUsize = AtomicUsize::new(0);
    struct Token;

    impl Drop for Token {
        fn drop(&mut self) {
            DROPS.fetch_add(1, Ordering::Relaxed);
        }
    }

    let domain = GrantRecorder::<_, 2>::new(
        ModelAllocator::new(ModelConfig {
            region_bytes: 256,
            max_alignment: 64,
            max_metadata_records: 4,
        })
        .expect("mapping succeeds"),
    );
    let mut source = Vec::<(), _>::new_in(&domain);
    let empty: Vec<u64, _> = source
        .try_map_in(&domain, |_| -> Result<_, ()> {
            panic!("empty source must not invoke callback")
        })
        .expect("mapping succeeds");
    assert!(empty.is_empty());
    for _ in 0..7 {
        source.try_push_reserved(()).expect("ZST capacity");
    }
    let count = Cell::new(0);
    let mapped = source
        .try_map_in(&domain, |_| {
            count.set(count.get() + 1);
            Ok::<_, ()>(Token)
        })
        .expect("mapping succeeds");
    assert_eq!(count.get(), 7);
    assert_eq!(mapped.len(), 7);
    assert_eq!(mapped.requested_bytes(), 0);
    assert_eq!(mapped.granted_bytes(), 0);
    assert_eq!(DROPS.load(Ordering::Relaxed), 0);
    drop(mapped);
    assert_eq!(DROPS.load(Ordering::Relaxed), 7);
    assert_eq!(domain.generation(), 0);
    assert_eq!(domain.live(), 0);
}

#[test]
fn understated_hint_does_not_authorize_a_write_past_capacity() {
    let mut storage = [const { MaybeUninit::uninit() }; 1024];
    let a = arena(&mut storage);
    let mut input = 0..20;
    let values =
        Vec::try_from_iter_in(from_fn(|| input.next()), &a).unwrap_or_else(|_| panic!("fits"));
    assert_eq!(values.as_slice(), &(0..20).collect::<StdVec<_>>());
}

#[test]
fn reserved_push_never_issues_or_consumes_a_full_slot() {
    struct Token(u32);
    let mut memory = [MaybeUninit::uninit(); 256];
    let a = arena(&mut memory);
    let mut v = Vec::new_in(&a as &dyn Release);
    let original = v
        .try_push_reserved(Token(7))
        .expect_err("empty vector has no slot");
    assert_eq!(a.used(), 0);
    v.try_reserve_with(1, ReservePolicy::exact())
        .expect("one exact slot");
    let receipt = v.allocation_request();
    let used = a.used(); // May include leading alignment padding in the arena.
    let ptr = v.as_ptr();
    assert!(v.try_push_reserved(original).is_ok());
    let refused = v
        .try_push_reserved(Token(8))
        .expect_err("full without issuance");
    assert_eq!(refused.0, 8);
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].0, 7);
    assert_eq!(v.as_ptr(), ptr);
    assert_eq!(v.allocation_request(), receipt);
    assert_eq!(a.used(), used);
}
