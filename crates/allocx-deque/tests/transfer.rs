use std::{
    cell::Cell,
    num::NonZeroUsize,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::from_ref,
    sync::atomic::{AtomicUsize, Ordering},
};

use allocx_core::{Domain, DomainMember, Release};
use allocx_deque::{LinkedList, TransferError};
use allocx_testkit::{
    FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig, TraceEvent,
    TracingAllocator,
};

type Entry = (usize, *const usize);

struct Sequence<A: Release> {
    list: LinkedList<usize, A>,
    expected: Vec<Entry>,
}

enum Parse {}

enum Output {}

struct Seed(u64);

struct Zst;

static DROPS: AtomicUsize = AtomicUsize::new(0);

#[repr(align(256))]
struct Aligned<'a> {
    label: &'a str,
    drops: &'a Cell<usize>,
    panics: bool,
}

impl Drop for Aligned<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
        assert!(!self.panics, "selected destructor");
    }
}

impl Drop for Zst {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::Relaxed);
    }
}

impl Seed {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 as usize % bound
    }
}

impl<A: DomainMember> Sequence<A> {
    fn new(allocator: A) -> Self {
        Self {
            list: LinkedList::new_in(allocator),
            expected: Vec::new(),
        }
    }

    fn check(&mut self) {
        assert_eq!(self.list.len(), self.expected.len());
        assert_eq!(self.list.is_empty(), self.expected.is_empty());
        let observe = |v: &usize| (*v, from_ref(v));
        assert!(
            self.list
                .iter()
                .map(observe)
                .eq(self.expected.iter().copied())
        );
        assert!(
            self.list
                .iter()
                .rev()
                .map(observe)
                .eq(self.expected.iter().rev().copied())
        );
        assert_eq!(
            self.list.front().map(observe),
            self.expected.first().copied()
        );
        assert_eq!(self.list.back().map(observe), self.expected.last().copied());
        let mut actual = self.list.iter_mut();
        let mut expected = self.expected.iter();
        for _ in 0..self.expected.len() {
            let (got, want) = if actual.len().is_multiple_of(2) {
                (actual.next(), expected.next())
            } else {
                (actual.next_back(), expected.next_back())
            };
            assert_eq!(got.as_deref().map(observe), want.copied());
        }
        assert!(actual.next_back().is_none());
        assert!(expected.next().is_none());
    }

    fn push(&mut self, value: usize, front: bool) -> bool {
        let result = if front {
            self.list.try_push_front(value)
        } else {
            self.list.try_push_back(value)
        };
        if let Err(error) = result {
            assert_eq!(error.into_value(), value);
            return false;
        }
        if front {
            self.expected
                .insert(0, (value, from_ref(self.list.front().expect("front"))));
        } else {
            self.expected
                .push((value, from_ref(self.list.back().expect("back"))));
        }
        true
    }

    fn exchange(&mut self, src: &mut Self, seed: &mut Seed) {
        let at = seed.below(self.expected.len() + 1);
        let start = seed.below(src.expected.len() + 1);
        let end = start + seed.below(src.expected.len() - start + 1);
        match seed.below(3) {
            0 => {
                self.list.try_append(&mut src.list).expect("append");
                self.expected.append(&mut src.expected);
            }
            1 => {
                self.list.try_splice(at, &mut src.list).expect("splice");
                self.expected.splice(at..at, src.expected.drain(..));
            }
            _ => {
                self.list
                    .try_splice_range(at, &mut src.list, start..end)
                    .expect("range");
                self.expected.splice(at..at, src.expected.drain(start..end));
            }
        }
    }
}

fn model() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 8192,
        max_alignment: 256,
        max_metadata_records: 48,
    })
    .expect("model")
}

#[test]
fn singleton_edge_moves_between_occupied_gaps_then_into_a_drop_guard() {
    let allocator = model();
    let trace = TracingAllocator::new(&allocator, 10).expect("trace");
    let root = Domain::new(&trace);
    let mut src = LinkedList::new_in(root.handle().tagged::<Parse>());
    let mut dst = LinkedList::new_in(root.handle().tagged::<Output>());
    for i in 0..3 {
        src.try_push_back(i).expect("source");
    }
    dst.try_push_back(3).expect("left");
    dst.try_push_back(4).expect("right");
    let moved = from_ref(src.iter().nth(1).expect("middle"));
    let before = trace.try_snapshot().expect("events");
    dst.try_splice_range(1, &mut src, 1..2)
        .expect("single interior node");
    assert_eq!(trace.try_snapshot().expect("events"), before);
    assert!(src.iter().copied().eq([0, 2]));
    assert!(dst.iter().rev().copied().eq([4, 1, 3]));
    let mut cursor = dst.cursor_at_mut(1).expect("before node");
    assert_eq!(from_ref(cursor.peek_next().expect("moved")), moved);
    assert_eq!(cursor.remove_next(), Some(1));
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(4));
    drop(src);
    let mut remaining = dst.into_iter();
    assert_eq!(remaining.next_back(), Some(4));
    drop(remaining);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
    let log = trace.try_snapshot().expect("events");
    assert!(!log.overflowed);
    assert_eq!(log.events.len(), 10);
}

#[test]
fn seeded_bidirectional_edits_preserve_values_addresses_and_ownership_after_failure() {
    let allocator = model();
    let faults = FaultInjectingAllocator::new(&allocator, NonZeroUsize::new(4));
    let root = Domain::new(&faults);
    let mut a = Sequence::new(root.handle());
    let mut b = Sequence::new(root.handle());
    let mut seed = Seed(0x12ab_cdef_f00d_babe);
    let mut failures = 0;
    let rounds = if cfg!(miri) { 60 } else { 8192 };
    for step in 0..rounds {
        let (dst, src) = if seed.below(2) == 1 {
            (&mut a, &mut b)
        } else {
            (&mut b, &mut a)
        };
        match seed.below(9) {
            0..=2 if dst.list.len() + src.list.len() < 40 => {
                if !dst.push(step, seed.below(2) == 0) {
                    failures += 1;
                }
            }
            3 => {
                assert_eq!(dst.list.pop_back(), dst.expected.pop().map(|entry| entry.0));
            }
            4 => {
                let expected = (!dst.expected.is_empty()).then(|| dst.expected.remove(0).0);
                assert_eq!(dst.list.pop_front(), expected);
            }
            _ => {
                let before = faults.requests_seen();
                dst.exchange(src, &mut seed);
                assert_eq!(faults.requests_seen(), before);
            }
        }
        dst.check();
        src.check();
        assert_eq!(
            allocator.inspect_stats().live_blocks(),
            Some(dst.list.len() + src.list.len())
        );
    }
    assert_eq!(failures, 1);
    drop(a);
    drop(b);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn erased_short_source_and_mutably_borrowed_handle_do_not_escape_into_nodes() {
    let allocator = model();
    let root = Domain::new(&allocator);
    let mut dst = LinkedList::new_in(root.handle().tagged::<Output>());
    let original;
    {
        let mut member = root.handle().tagged::<Parse>();
        let erased: &mut dyn DomainMember = &mut member;
        let mut src = LinkedList::new_in(erased);
        assert!(src.try_push_back(41).is_ok());
        original = from_ref(src.front().expect("source"));
        dst.try_append(&mut src).expect("same domain");
        assert!(src.try_push_front(42).is_ok());
        assert_eq!(src.pop_back(), Some(42));
    }
    let mut moved = dst;
    assert_eq!(from_ref(moved.back().expect("destination")), original);
    assert_eq!(moved.pop_front(), Some(41));
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn aligned_borrowed_nonclone_values_survive_clear_unwind_after_transfer() {
    let allocator = model();
    let root = Domain::new(&allocator);
    let label = String::from("borrowed");
    let drops = Cell::new(0);
    let mut dst = LinkedList::new_in(root.handle().tagged::<Output>());
    let mut src = LinkedList::new_in(root.handle().tagged::<Parse>());
    for panics in [false, true, false] {
        assert!(
            src.try_push_back(Aligned {
                label: &label,
                drops: &drops,
                panics
            })
            .is_ok()
        );
    }
    let first = from_ref(src.front().expect("front"));
    assert!(first.is_aligned());
    dst.try_splice(0, &mut src).expect("whole source");
    drop(src);
    assert_eq!(drops.get(), 0);
    assert!(catch_unwind(AssertUnwindSafe(|| dst.clear())).is_err());
    assert_eq!(drops.get(), 2);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(1));
    assert_eq!(dst.len(), 1);
    assert_eq!(from_ref(dst.front().expect("survivor")), first);
    assert_eq!(dst.back().expect("back").label, label);
    drop(dst);
    assert_eq!(drops.get(), 3);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn zst_drop_and_exact_nonzero_requests_remain_one_per_node() {
    let allocator = model();
    let trace = TracingAllocator::new(&allocator, 8).expect("trace");
    let root = Domain::new(&trace);
    let mut dst = LinkedList::new_in(root.handle().tagged::<Output>());
    let mut src = LinkedList::new_in(root.handle().tagged::<Parse>());
    for _ in 0..4 {
        assert!(src.try_push_front(Zst).is_ok());
    }
    let before = trace.try_snapshot().expect("events");
    dst.try_splice_range(0, &mut src, 1..3).expect("middle");
    assert_eq!(trace.try_snapshot().expect("events"), before);
    assert_eq!(DROPS.load(Ordering::Relaxed), 0);
    drop(src);
    assert_eq!(DROPS.load(Ordering::Relaxed), 2);
    drop(dst);
    assert_eq!(DROPS.load(Ordering::Relaxed), 4);
    let after = trace.try_snapshot().expect("events");
    assert!(!after.overflowed);
    assert_eq!(after.events.len(), 8);
    for (allocated, released) in before.events.iter().zip(&after.events[4..]) {
        let TraceEvent::Allocate {
            request, granted, ..
        } = allocated
        else {
            panic!("allocation")
        };
        assert_eq!(request.layout().size(), 2 * size_of::<usize>());
        assert_eq!(*granted, Some(request.layout().size()));
        assert!(
            matches!(released, TraceEvent::Release { request: actual, granted: returned, .. } if actual == request && returned == granted)
        );
    }
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn distinct_anchors_refuse_tagged_transfers_without_changing_either_list() {
    let allocator = model();
    let trace = TracingAllocator::new(&allocator, 6).expect("trace");
    let a = Domain::new(&trace);
    let b = Domain::new(&trace);
    let mut src = LinkedList::new_in(a.handle().tagged::<Parse>());
    let mut dst = LinkedList::new_in(b.handle().tagged::<Output>());
    src.try_push_back(1).expect("first");
    src.try_push_back(2).expect("second");
    dst.try_push_back(3).expect("destination");
    let addresses = |v: &i32| (*v, from_ref(v));
    let source = src.iter().map(addresses).collect::<Vec<_>>();
    let destination = dst.iter().map(addresses).collect::<Vec<_>>();
    let before = trace.try_snapshot().expect("events");
    assert_eq!(dst.try_append(&mut src), Err(TransferError::DomainUnproven));
    assert_eq!(
        dst.try_splice_range(1, &mut src, 1..2),
        Err(TransferError::DomainUnproven)
    );
    assert!(src.iter().map(addresses).eq(source));
    assert!(dst.iter().map(addresses).eq(destination));
    assert_eq!((src.len(), dst.len()), (2, 1));
    assert_eq!(trace.try_snapshot().expect("events"), before);
    drop(src);
    drop(dst);
    assert_eq!(allocator.inspect_stats().live_blocks(), Some(0));
}
