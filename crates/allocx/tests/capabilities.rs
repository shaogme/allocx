#![cfg(all(
    feature = "vec",
    feature = "string",
    feature = "deque",
    feature = "binary-heap",
    feature = "box",
    feature = "btree",
    feature = "rc",
    feature = "cow",
))]

use core::{
    cell::Cell,
    cmp::Ordering,
    fmt::Debug,
    iter::{from_fn, once},
    num::NonZeroUsize,
    ptr,
};
use std::{
    collections::{BTreeMap as StdMap, BTreeSet as StdSet},
    panic::{AssertUnwindSafe, catch_unwind},
};

use allocx::{
    ViaClone,
    binary_heap::BinaryHeap,
    boxed::Box,
    btree::{BTreeMap as OrderedMap, BTreeSet as OrderedSet, Classic},
    core::{
        AllocError, BuildError, CollectParts, InsertErrorKind, InspectableRelease, NewIn,
        PushError, RecoverBuild, RefCountError, Release, ReserveError, TryClone, TryDowngrade,
        TryExtend, TryFromBorrowedIn, TryFromIterIn, TryInsertAt, TryNewIn, TryPush, TryPushBack,
        TryPushFront, TryReserve, TryUpgrade, TryWithCapacityIn,
    },
    cow::Cow,
    deque::{LinkedList, VecDeque},
    rc::Rc,
    string::String as DomainString,
    vec::Vec as DomainVec,
};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

#[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
use allocx::arc::Arc;

#[cfg(feature = "panic-api")]
use allocx::{
    PanicClone,
    core::panic_report::{DescribePanic, PanicCause},
};

type BTreeMap<K, V, A> = OrderedMap<K, V, A, Classic>;
type BTreeSet<K, A> = OrderedSet<K, A, Classic>;
type PlusMap<K, V, A> = OrderedMap<K, V, A>;
type PlusSet<K, A> = OrderedSet<K, A>;

fn domain() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 32_768,
        max_alignment: 64,
        max_metadata_records: 32,
    })
    .expect("model")
}

fn endpoints<C: TryPushFront<u8> + TryPushBack<u8>>(owner: &mut C) {
    owner.try_push_front(2).expect("first");
    owner.try_push_front(1).expect("front");
    owner.try_push_back(3).expect("back");
}

#[test]
fn independent_capabilities_preserve_input_and_use_byte_units_for_strings() {
    let domain = domain();
    let inspected: &dyn InspectableRelease = &domain;
    let mut vec: DomainVec<u8, _> =
        TryWithCapacityIn::try_with_capacity_in(2, inspected).expect("vec");
    let mut ring: VecDeque<u8, _> =
        TryWithCapacityIn::try_with_capacity_in(2, inspected).expect("ring");
    let mut list: LinkedList<u8, _> = NewIn::new_in(inspected);
    let mut heap: BinaryHeap<u8, _> =
        TryWithCapacityIn::try_with_capacity_in(2, inspected).expect("heap");
    TryReserve::try_reserve(&mut ring, 4).expect("ring reserve");
    TryReserve::try_reserve(&mut vec, 4).expect("vec reserve");
    endpoints(&mut list);
    endpoints(&mut ring);
    TryPush::try_push(&mut heap, 3).expect("heap push");
    TryPush::try_push(&mut vec, 1).expect("first");
    TryExtend::try_extend(&mut vec, &mut [3].into_iter()).expect("last");
    TryInsertAt::try_insert_at(&mut vec, 1, 2).expect("middle");
    assert_eq!(vec.as_slice(), &[1, 2, 3]);
    assert_eq!(heap.peek(), Some(&3));
    assert!(ring.iter().eq(list.iter()));
    let error = TryInsertAt::try_insert_at(&mut ring, 4, 7).expect_err("invalid index");
    assert_eq!(
        error.error(),
        InsertErrorKind::OutOfBounds { index: 4, len: 3 }
    );
    assert_eq!(error.into_value(), 7);
    assert!(ring.iter().eq(vec.iter()));

    let fault = FaultInjectingAllocator::new(&domain, NonZeroUsize::new(2));
    let mut text: DomainString<_> =
        TryWithCapacityIn::try_with_capacity_in(4, &fault).expect("bytes");
    TryReserve::try_reserve(&mut text, 4).expect("existing byte capacity");
    TryPush::try_push(&mut text, '甲').expect("three bytes");
    let rejected: PushError<char> = text.try_push('乙').expect_err("growth");
    assert_eq!(
        rejected.error(),
        ReserveError::Alloc(AllocError::exhausted())
    );
    assert_eq!(rejected.into_value(), '乙');
    assert_eq!(text.as_str(), "甲");
    assert_eq!(text.usable_capacity(), 4);
    TryExtend::try_extend(&mut text, &mut ['乙'].into_iter()).expect("retry");
    assert_eq!(text.as_str(), "甲乙");
}

fn recover<C, I>(input: I, allocator: C::Allocator) -> CollectParts<C, Option<C::Item>, I>
where
    C: TryFromIterIn,
    I: Iterator<Item = C::Item>,
{
    let Err(error) = C::try_from_iter_in(input, allocator) else {
        panic!("expected failure");
    };
    let parts = RecoverBuild::into_parts(error);
    CollectParts {
        error: parts.error,
        partial: parts.partial,
        failed: parts.failed.into(),
        remaining: parts.remaining,
    }
}

#[test]
fn generic_collection_distinguishes_initial_reserve_from_a_rejected_item() {
    let domain = domain();
    let next = Cell::new(0);
    let source = (0..6).inspect(|_| next.set(next.get() + 1));
    let initial = FaultInjectingAllocator::new(&domain, NonZeroUsize::new(1));
    let empty = recover::<DomainVec<_, _>, _>(source, &initial);
    assert_eq!(empty.failed, None);
    assert!(empty.partial.is_empty());
    assert_eq!(next.get(), 0);
    assert!(empty.remaining.eq(0..6));

    let growth = FaultInjectingAllocator::new(&domain, NonZeroUsize::new(2));
    let source = ['a', 'b', 'c', 'd', '甲', '乙']
        .into_iter()
        .filter(|_| true);
    let failure = recover::<DomainString<_>, _>(source, &growth);
    assert_eq!(failure.partial.as_str(), "abcd");
    assert_eq!(failure.failed, Some('甲'));
    let mut resumed = failure.partial;
    let mut pending = failure.failed.into_iter().chain(failure.remaining);
    TryExtend::try_extend(&mut resumed, &mut pending).expect("resume");
    assert_eq!(resumed.as_str(), "abcd甲乙");
}

#[derive(Debug)]
struct Identity {
    group: u16,
    serial: u16,
}

impl PartialEq for Identity {
    fn eq(&self, other: &Self) -> bool {
        self.group == other.group
    }
}

impl Eq for Identity {}

impl Ord for Identity {
    fn cmp(&self, other: &Self) -> Ordering {
        self.group.cmp(&other.group)
    }
}

impl PartialOrd for Identity {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[test]
fn trees_always_return_an_item_and_keep_the_first_equal_key_in_the_prefix() {
    let domain = domain();
    let ids = || {
        (0..200).map(|serial| Identity {
            group: serial / 2,
            serial,
        })
    };
    macro_rules! check {
        ($map:ident, $set:ident) => {{
            let dst = FaultInjectingAllocator::new(&domain, NonZeroUsize::new(2));
            let input = ids().map(|k| {
                let serial = k.serial;
                (k, serial)
            });
            let Err(error) = <$map<_, _, _> as TryFromIterIn>::try_from_iter_in(input, &dst) else {
                panic!("second node should fail");
            };
            let mut parts = error.into_parts();
            let (key, value) = parts.failed;
            assert_eq!(value, key.serial);
            assert_eq!(
                parts.remaining.next().expect("tail").0.serial,
                key.serial + 1
            );
            let (first, last_value) = parts.partial.first_key_value().expect("prefix");
            assert_eq!((first.serial, *last_value), (0, 1));
            let dst = FaultInjectingAllocator::new(&domain, NonZeroUsize::new(2));
            let Err(error) = <$set<_, _> as TryFromIterIn>::try_from_iter_in(ids(), &dst) else {
                panic!("second node should fail");
            };
            let mut parts = error.into_parts();
            let failed: Identity = parts.failed;
            assert_eq!(parts.partial.first().expect("prefix").serial, 0);
            assert_eq!(
                parts.remaining.next().expect("tail").serial,
                failed.serial + 1
            );
        }};
    }
    check!(BTreeMap, BTreeSet);
    check!(PlusMap, PlusSet);
    assert_eq!(domain.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn borrowed_views_recover_the_exact_handle_before_cow_commits() {
    let domain = domain();
    let fail_once = FaultInjectingAllocator::new(&domain, NonZeroUsize::new(1));
    let allocator: &dyn Release = &fail_once;
    let mut cow = Cow::borrowed("text", allocator);
    let Err(failure) = cow.try_to_mut() else {
        panic!("first request")
    };
    assert!(ptr::eq(failure.into_parts().1, allocator));
    assert!(cow.is_borrowed());
    let Ok(owned) = cow.try_to_mut() else {
        panic!("retry")
    };
    owned.try_push('!').expect("mutate");
    assert_eq!(&*cow, "text!");
    let Ok(values) =
        <DomainVec<_, _> as TryFromBorrowedIn<[u8], _>>::try_from_borrowed_in(&[3, 4], allocator)
    else {
        panic!("slice copy");
    };
    assert_eq!(values.as_slice(), &[3, 4]);
}

struct Payload(u32);

#[cfg(feature = "panic-api")]
impl DescribePanic for Payload {
    fn panic_cause(&self) -> PanicCause {
        PanicCause::external(7, 19)
    }
}

fn failed_build<C: TryNewIn<Payload, FaultInjectingAllocator<ModelAllocator>>>() {
    let allocator = FaultInjectingAllocator::new(domain(), NonZeroUsize::new(1));
    let Err(error) = C::try_new_in(Payload(11), allocator) else {
        panic!("deliberate failure");
    };
    let error: BuildError<_, _> = error;
    let parts = error.into_parts();
    assert_eq!(parts.value.0, 11);
    assert_eq!(parts.allocator.requests_seen(), 1);
}

fn duplicate_handle<T: TryClone<Error = RefCountError>>(value: &T) -> T {
    TryClone::try_clone(value).expect("increment")
}

#[test]
fn control_blocks_share_one_error_identity_and_do_not_clone_inputs() {
    failed_build::<Box<Payload, FaultInjectingAllocator<ModelAllocator>>>();
    macro_rules! family {
        ($owner:ident) => {{
            failed_build::<$owner<Payload, FaultInjectingAllocator<ModelAllocator>>>();
            let dst = domain();
            let traced = FaultInjectingAllocator::new(&dst, None);
            let Ok(value) = <$owner<_, _> as TryNewIn<_, _>>::try_new_in(Payload(17), &traced)
            else {
                panic!("control block");
            };
            let weak = TryDowngrade::try_downgrade(&value).expect("downgrade");
            let second_weak = duplicate_handle(&weak);
            let copy = duplicate_handle(&value);
            assert_eq!($owner::strong_count(&value), 2);
            assert_eq!($owner::weak_count(&value), 2);
            assert_eq!(
                TryUpgrade::try_upgrade(&weak)
                    .expect("upgrade")
                    .expect("alive")
                    .0,
                17
            );
            let Err(copy) = $owner::try_unwrap(copy) else {
                panic!("two owners")
            };
            drop(copy);
            drop(value);
            assert!(matches!(TryUpgrade::try_upgrade(&weak), Ok(None)));
            drop(weak);
            assert_eq!(dst.inspect_stats().live_blocks(), Some(1));
            drop(second_weak);
            assert_eq!(dst.inspect_stats().live_blocks(), Some(0));
            assert_eq!(traced.requests_seen(), 1);
        }};
    }
    family!(Rc);
    #[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
    family!(Arc);
}

#[test]
fn standard_clone_adapter_does_not_require_a_blanket_implementation() {
    let input = ViaClone::new(42);
    assert_eq!(
        TryClone::try_clone(&input)
            .expect("infallible")
            .into_inner(),
        42
    );
}

#[cfg(feature = "panic-api")]
#[test]
fn panic_adapter_calls_the_fallible_operation_once_without_formatting_its_error() {
    struct Local<'a>(&'a Cell<usize>);

    impl TryClone for Local<'_> {
        type Error = Payload;

        fn try_clone(&self) -> Result<Self, Self::Error> {
            self.0.set(self.0.get() + 1);
            if self.0.get() == 1 {
                Ok(Self(self.0))
            } else {
                Err(Payload(7))
            }
        }
    }

    let calls = Cell::new(0);
    let wrapped = PanicClone::new(Local(&calls));
    assert_eq!(wrapped.clone().get().0.get(), 1);
    let error = catch_unwind(AssertUnwindSafe(|| wrapped.clone()))
        .err()
        .expect("clone failure");
    let message = error.downcast_ref::<String>().expect("formatted report");
    assert!(message.contains("PanicClone::clone") && message.contains("external domain=7 code=19"));
    assert_eq!(
        PanicClone::new(ViaClone::new(3))
            .clone()
            .into_inner()
            .into_inner(),
        3
    );
    assert_eq!(calls.get(), 2);
}

fn exercise_build<C, T>(
    allocator: C::Allocator,
    data: &[T],
    expect_failure: bool,
    verify: impl Fn(&C, &[T]),
) where
    C: TryFromIterIn<Item = T> + TryExtend<T>,
    T: Copy + Eq + Debug,
{
    let read = Cell::new(0_usize);
    let input = data
        .iter()
        .copied()
        .filter(|_| true)
        .inspect(|_| read.set(read.get() + 1));
    let result = C::try_from_iter_in(input, allocator);
    assert_eq!(result.is_err(), expect_failure);
    let mut collection = match result {
        Ok(collection) => collection,
        Err(error) => {
            let parts = RecoverBuild::into_parts(error);
            let failed: Option<T> = parts.failed.into();
            let index = read.get().checked_sub(1).expect("the lower bound is zero");
            assert_eq!(parts.error, ReserveError::Alloc(AllocError::exhausted()));
            assert_eq!(failed, Some(data[index]));
            verify(&parts.partial, &data[..index]);
            let mut remaining = parts.remaining;
            let next = remaining.next();
            assert_eq!(next, data.get(index + 1).copied());
            let mut pending = failed.into_iter().chain(next).chain(remaining);
            let mut partial = parts.partial;
            TryExtend::try_extend(&mut partial, &mut pending).expect("retry");
            partial
        }
    };
    assert_eq!(read.get(), data.len());
    verify(&collection, data);
    let mut polls = 0;
    let mut paused = from_fn(|| {
        polls += 1;
        (polls == 2).then(|| data[0])
    });
    TryExtend::try_extend(&mut collection, &mut paused).expect("stop at first None");
    assert_eq!(paused.next(), Some(data[0]));
    verify(&collection, data);
}

#[test]
fn every_observed_allocation_can_fail_without_losing_the_prefix_or_pending_input() {
    macro_rules! sweep {
        ($container:ty, $items:expr, $verify:expr) => {{
            let run = |request| {
                let allocator = domain();
                let fault = FaultInjectingAllocator::new(&allocator, NonZeroUsize::new(request));
                exercise_build::<$container, _>(&fault, $items, request != 0, $verify);
                assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
                fault.requests_seen()
            };
            let total = run(0);
            assert!(total > 1);
            for request in 1..=total {
                run(request);
            }
        }};
    }

    let numbers: Vec<_> = (0_u8..23).map(|i| (17 * u16::from(i) % 23) as u8).collect();
    sweep!(DomainVec<_, _>, &numbers, |v, s| assert_eq!(v.as_slice(), s));
    sweep!(VecDeque<_, _>, &numbers, |v, s| assert!(v.iter().eq(s)));
    sweep!(LinkedList<_, _>, &numbers, |v, s| assert!(v.iter().eq(s)));
    sweep!(BinaryHeap<_, _>, &numbers, |heap, s| {
        let mut copy = heap.try_clone_in(domain()).expect("clone");
        let mut sorted = s.to_vec();
        sorted.sort_unstable();
        for value in sorted.into_iter().rev() {
            assert_eq!(copy.pop(), Some(value));
        }
        assert!(copy.is_empty());
    });
    let chars: Vec<_> = "hello 世界🌲αβγ🌿".chars().collect();
    sweep!(DomainString<_>, &chars, |text, s| assert!(
        text.chars().eq(s.iter().copied())
    ));
    let pairs: Vec<_> = (0_u16..200).map(|i| (i / 2, i)).collect();
    let keys: Vec<_> = pairs.iter().map(|&(k, _)| k).collect();
    macro_rules! trees {
        ($map:ident, $set:ident) => {{
            sweep!($map<_, _, _>, &pairs, |map, s| {
                let reference: StdMap<_, _> = s.iter().copied().collect();
                assert!(map.iter().eq(reference.iter()));
            });
            sweep!($set<_, _>, &keys, |set, s| {
                let reference: StdSet<_> = s.iter().copied().collect();
                assert!(set.iter().eq(reference.iter()));
            });
        }};
    }
    trees!(BTreeMap, BTreeSet);
    trees!(PlusMap, PlusSet);
}

#[test]
fn an_optional_item_is_not_a_failed_reservation_and_repeated_retries_do_not_replay() {
    let allocator = domain();
    let inner = FaultInjectingAllocator::new(&allocator, NonZeroUsize::new(2));
    let outer = FaultInjectingAllocator::new(&inner, NonZeroUsize::new(2));
    let data = [Some(1), None, Some(3)];
    let parts = recover::<LinkedList<_, _>, _>(data.into_iter(), &outer);
    assert_eq!(parts.failed, Some(None));
    let mut list = parts.partial;
    let mut pending = parts.failed.into_iter().chain(parts.remaining);
    let error = list.try_extend(&mut pending).expect_err("second failure");
    assert_eq!(list.len(), 1);
    let failed = error.into_value();
    assert_eq!(failed, None);
    assert_eq!(pending.size_hint().0, 1);
    list.try_extend(&mut once(failed).chain(pending))
        .expect("resume once");
    assert!(list.into_iter().eq(data));
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn a_panicking_iterator_does_not_undo_previous_appends() {
    let allocator = domain();
    let mut queue = VecDeque::new_in(&allocator);
    let mut stream = (0..5).inspect(|item| assert_ne!(*item, 3));
    assert!(catch_unwind(AssertUnwindSafe(|| queue.try_extend(&mut stream))).is_err());
    assert!(queue.into_iter().eq(0..3));
    assert_eq!(stream.next(), Some(4));
}
