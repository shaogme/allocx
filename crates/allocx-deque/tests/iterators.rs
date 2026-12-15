use core::{cell::Cell, iter::FusedIterator, num::NonZeroUsize, ops::Range};
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx_deque::{IntoIter, LinkedList, LinkedListIntoIter, VecDeque};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

fn domain() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 8192,
        max_alignment: 128,
        max_metadata_records: 24,
    })
    .expect("model")
}

fn consume<I>(mut iter: I, mut expected: Range<i32>)
where
    I: ExactSizeIterator<Item = i32> + DoubleEndedIterator + FusedIterator,
{
    let mut front = true;
    while !expected.is_empty() {
        assert_eq!(iter.len(), expected.len());
        assert_eq!(iter.size_hint(), expected.size_hint());
        if front {
            assert_eq!(iter.next(), expected.next());
        } else {
            assert_eq!(iter.next_back(), expected.next_back());
        }
        front = !front;
    }
    assert_eq!(iter.size_hint(), (0, Some(0)));
    assert_eq!(iter.next_back(), None);
    assert_eq!(iter.next(), None);
    assert_eq!(iter.next_back(), None);
}

#[test]
fn both_ends_meet_once_for_every_length_including_a_wrapped_ring() {
    let a = domain();
    for len in 0..=8 {
        let mut ring = VecDeque::try_with_capacity_in(8, &a).expect("ring");
        ring.try_extend(&mut (0..8)).expect("fill");
        for i in 0..(8 - len) {
            assert_eq!(ring.pop_front(), Some(i));
        }
        for _ in 0..3 {
            if let Some(front) = ring.pop_front() {
                ring.try_push_back(front + len).expect("rotate");
            }
        }
        let expected = (11 - len)..11;
        let Ok(mut list) = LinkedList::try_from_iter_in(expected.clone(), &a) else {
            panic!("nodes")
        };
        assert!((&ring).into_iter().copied().eq(expected.clone()));
        assert!((&list).into_iter().copied().eq(expected.clone()));
        for value in &mut ring {
            *value += 2;
        }
        for value in &mut list {
            *value += 2;
        }
        let list: LinkedListIntoIter<_, _> = list.into_iter();
        let ring: IntoIter<_, _> = ring.into_iter();
        consume(list, (13 - len)..13);
        consume(ring, (13 - len)..13);
        assert_eq!(a.inspect_stats().live_blocks(), Some(0));
    }
}

#[test]
fn mixed_mutable_borrows_remain_disjoint_and_nth_uses_logical_order() {
    let a = domain();
    macro_rules! check {
        ($ty:ident) => {{
            let Ok(mut values) = $ty::try_from_iter_in(0..6, &a) else {
                panic!("sequence")
            };
            let mut iter = (&mut values).into_iter();
            let first = iter.next().expect("head");
            let last = iter.next_back().expect("tail");
            *iter.nth(1).expect("middle") = 10;
            *first = 8;
            *last = 9;
            assert!(values.iter().copied().eq([8, 1, 10, 3, 4, 9]));
            let mut reversed = values.into_iter().rev();
            assert_eq!(reversed.next(), Some(9));
            assert_eq!(reversed.nth_back(1), Some(1));
            assert_eq!(reversed.nth(6), None);
            assert_eq!(reversed.next_back(), None);
        }};
    }
    check!(VecDeque);
    check!(LinkedList);
}

#[repr(align(128))]
struct Payload<'a>(&'a Cell<usize>);

impl Drop for Payload<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

#[test]
fn yielded_values_outlive_the_owner_and_early_drop_or_unwind_releases_only_the_rest() {
    let a = domain();
    macro_rules! check {
        ($ty:ident,$after_two:expr) => {{
            let counts = [const { Cell::new(0) }; 7];
            let traced = FaultInjectingAllocator::new(&a, None);
            let Ok(values) = $ty::try_from_iter_in(counts.iter().map(Payload), &traced) else {
                panic!("over-aligned")
            };
            let before = traced.requests_seen();
            let mut iter = values.into_iter();
            let head = iter.next().expect("front");
            let tail = iter.next_back().expect("back");
            assert_eq!(a.inspect_stats().live_blocks(), Some($after_two));
            assert_eq!(traced.requests_seen(), before);
            assert!(
                catch_unwind(AssertUnwindSafe(move || {
                    let mut iter = iter;
                    let _value = iter.next();
                    panic!("consumer panicked");
                }))
                .is_err()
            );
            assert_eq!(counts.each_ref().map(Cell::get), [0, 1, 1, 1, 1, 1, 0]);
            assert_eq!(a.inspect_stats().live_blocks(), Some(0));
            drop(head);
            drop(tail);
            assert_eq!(counts.map(Cell::into_inner), [1; 7]);
        }};
    }
    check!(VecDeque, 1);
    check!(LinkedList, 5);
}

#[test]
fn abandoning_the_error_or_keeping_its_tail_drops_each_payload_once() {
    let a = domain();
    for keep_tail in [true, false] {
        let counts = [const { Cell::new(0) }; 5];
        let fault = FaultInjectingAllocator::new(&a, NonZeroUsize::new(3));
        let Err(err) = LinkedList::try_from_iter_in(counts.each_ref().map(Payload), &fault) else {
            panic!("third allocation")
        };
        if keep_tail {
            let parts = err.into_parts();
            drop(parts.partial);
            assert_eq!(counts.each_ref().map(Cell::get), [1, 1, 0, 0, 0]);
            drop(parts.failed);
            assert_eq!(counts.each_ref().map(Cell::get), [1, 1, 1, 0, 0]);
            drop(parts.remaining);
        } else {
            drop(err);
        }
        assert_eq!(counts.map(Cell::into_inner), [1; 5]);
        assert_eq!(a.inspect_stats().live_blocks(), Some(0));
    }
}

struct Zst;

thread_local! {
    static DROPS: Cell<usize> = const { Cell::new(0) };
}

impl Drop for Zst {
    fn drop(&mut self) {
        DROPS.set(DROPS.get() + 1);
    }
}

#[test]
fn breaking_early_still_drops_every_zero_sized_value() {
    let a = domain();
    macro_rules! check {
        ($ty:ident) => {{
            DROPS.set(0);
            let Ok(values) = $ty::try_from_iter_in((0..5).map(|_| Zst), &a) else {
                panic!("zsts")
            };
            for (i, _value) in values.into_iter().enumerate() {
                if i == 1 {
                    break;
                }
            }
            assert_eq!(DROPS.get(), 5);
            assert_eq!(a.inspect_stats().live_blocks(), Some(0));
        }};
    }
    check!(VecDeque);
    check!(LinkedList);
}
