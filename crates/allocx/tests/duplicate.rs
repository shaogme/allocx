#![cfg(all(
    feature = "vec",
    feature = "string",
    feature = "box",
    feature = "binary-heap",
    feature = "deque",
    feature = "btree",
))]

use core::{cell::Cell, cmp::Ordering, num::NonZeroUsize, ptr};
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx::{
    binary_heap::BinaryHeap,
    boxed::Box,
    btree::{BTreeMap as OrderedMap, BTreeSet as OrderedSet, Classic},
    core::{
        AllocError, AllocGoal, Allocate, AllocatorAware, LiveBlock, MapBuildError, Release,
        ReserveError, TryClone, TryCloneIn,
    },
    deque::{LinkedList, VecDeque},
    string::String,
    vec::{ReservePolicy, Vec as DomainVec},
};
use allocx_testkit::{
    FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig, TraceEvent,
    TracingAllocator,
};

type BTreeMap<K, V, A> = OrderedMap<K, V, A, Classic>;
type BTreeSet<K, A> = OrderedSet<K, A, Classic>;
type PlusMap<K, V, A> = OrderedMap<K, V, A>;
type PlusSet<K, A> = OrderedSet<K, A>;

fn domain() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 128 * 1024,
        max_alignment: 128,
        max_metadata_records: 128,
    })
    .expect("model")
}

fn duplicate<T: TryClone>(source: &T) -> Result<T, T::Error> {
    <T as TryClone>::try_clone(source)
}

fn rebind<T: TryCloneIn, B: Release>(
    source: &T,
    allocator: B,
) -> Result<T::Cloned<B>, ReserveError> {
    <T as TryCloneIn>::try_clone_in(source, allocator)
}

#[derive(Default)]
struct Counts {
    live: Cell<usize>,
    comparisons: Cell<usize>,
    fail_after: Cell<Option<usize>>,
}

#[repr(align(64))]
struct Key<'a> {
    id: u16,
    counts: &'a Counts,
}

impl<'a> Key<'a> {
    fn new(id: u16, counts: &'a Counts) -> Self {
        counts.live.set(counts.live.get() + 1);
        Self { id, counts }
    }
}

impl PartialEq for Key<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for Key<'_> {}

impl PartialOrd for Key<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Key<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        let comparisons = &self.counts.comparisons;
        comparisons.set(comparisons.get() + 1);
        self.id.cmp(&other.id)
    }
}

impl Clone for Key<'_> {
    fn clone(&self) -> Self {
        if let Some(remaining) = self.counts.fail_after.get() {
            assert_ne!(remaining, 0, "injected clone panic");
            self.counts.fail_after.set(Some(remaining - 1));
        }
        Self::new(self.id, self.counts)
    }
}

impl Drop for Key<'_> {
    fn drop(&mut self) {
        self.counts.live.set(self.counts.live.get() - 1);
    }
}

fn audit_failures<T: TryCloneIn>(
    source: &T,
    requests: usize,
    counts: &Counts,
    panic_after: Option<usize>,
) {
    let target = domain();
    let live = counts.live.get();
    for index in 1..=requests {
        let fault = FaultInjectingAllocator::new(&target, NonZeroUsize::new(index));
        assert!(matches!(
            rebind(source, &fault),
            Err(ReserveError::Alloc(_))
        ));
        assert_eq!(fault.requests_seen(), index);
        assert_eq!(counts.live.get(), live);
        assert_eq!(target.inspect_stats().live_blocks(), Some(0));
    }
    if let Some(n) = panic_after {
        counts.fail_after.set(Some(n));
        let result = catch_unwind(AssertUnwindSafe(|| rebind(source, &target)));
        counts.fail_after.set(None);
        assert!(result.is_err());
        assert_eq!(counts.live.get(), live);
        assert_eq!(target.inspect_stats().live_blocks(), Some(0));
    }
}

// Exercise concrete methods as well as generic dispatch. Inspect each rebound
// type directly rather than erasing the handle lifetime or assuming Cloned<B> = Self.
macro_rules! audit {
    ($owner:expr, $counts:expr, $panic_after:expr, |$v:ident| $snapshot:expr) => {{
        let source = &$owner;
        let counts = &$counts;
        let live = counts.live.get();
        let comparisons = counts.comparisons.get();
        let $v = source;
        let expected = $snapshot;
        for copy in [duplicate(source), source.try_clone()] {
            let $v = copy.expect("cloned handle");
            assert_eq!($snapshot, expected);
        }
        let target = domain();
        let first = TracingAllocator::new(&target, 256).expect("trait trace");
        let second = TracingAllocator::new(&target, 256).expect("inherent trace");
        for (copy, allocator) in [
            (rebind(source, &first), &first),
            (source.try_clone_in(&second), &second),
        ] {
            let $v = copy.expect("explicit handle");
            assert!(ptr::eq(*AllocatorAware::allocator(&$v), allocator));
            assert_eq!($snapshot, expected);
        }
        let trace = first.try_snapshot().expect("trace");
        assert!(!trace.overflowed);
        assert_eq!(trace, second.try_snapshot().expect("trace"));
        assert_eq!(target.inspect_stats().live_blocks(), Some(0));
        let requests = trace
            .events
            .iter()
            .filter(|event| matches!(event, TraceEvent::Allocate { .. }))
            .count();
        assert_eq!(trace.events.len(), requests * 2);
        audit_failures(source, requests, counts, $panic_after);
        let $v = source;
        assert_eq!($snapshot, expected);
        assert_eq!(counts.live.get(), live);
        assert_eq!(counts.comparisons.get(), comparisons);
    }};
}

#[test]
fn all_storage_owners_preserve_contents_requests_and_drop_ownership() {
    let src = domain();
    let counts = Counts::default();
    let key = |id| Key::new(id, &counts);
    {
        let mut vec = DomainVec::new_in(&src);
        let mut deque = VecDeque::try_with_capacity_in(8, &src).expect("ring");
        let mut list = LinkedList::new_in(&src);
        let mut heap = BinaryHeap::new_in(&src);
        let mut tree = BTreeMap::with_backend_in(&src);
        let mut plus = PlusMap::new_in(&src);
        let mut set = BTreeSet::with_backend_in(&src);
        let mut plus_set = PlusSet::new_in(&src);
        // Span multiple leaves in both trees, including the 64-entry B+ leaves.
        for id in 0..72 {
            assert!(tree.try_insert(key(id), id).is_ok());
            assert!(set.try_insert(key(id)).is_ok());
            assert!(plus.try_insert(key(id), id).is_ok());
            assert!(plus_set.try_insert(key(id)).is_ok());
        }
        for id in 0..8 {
            assert!(vec.try_push(key(id)).is_ok());
            assert!(deque.try_push_back(key(id)).is_ok());
            assert!(list.try_push_back(key(id)).is_ok());
            assert!(heap.try_push(key(id)).is_ok());
        }
        for id in 8..11 {
            drop(deque.pop_front());
            assert!(deque.try_push_back(key(id)).is_ok());
        }
        let boxed = Box::try_new_in(key(42), &src).ok().expect("box");
        let text = String::try_from_str_in("🦀ab", &src).expect("string");
        audit!(vec, counts, Some(3), |v| v
            .iter()
            .map(|x| x.id)
            .collect::<Vec<_>>());
        audit!(deque, counts, Some(3), |v| v
            .iter()
            .map(|x| x.id)
            .collect::<Vec<_>>());
        audit!(list, counts, Some(3), |v| v
            .iter()
            .map(|x| x.id)
            .collect::<Vec<_>>());
        audit!(heap, counts, Some(3), |v| v
            .iter()
            .map(|x| x.id)
            .collect::<Vec<_>>());
        audit!(boxed, counts, Some(0), |v| v.get().id);
        audit!(text, counts, None, |v| v.as_str().to_owned());
        audit!(tree, counts, Some(40), |v| v
            .iter()
            .map(|(k, v)| (k.id, *v))
            .collect::<Vec<_>>());
        audit!(plus, counts, Some(40), |v| v
            .iter()
            .map(|(k, v)| (k.id, *v))
            .collect::<Vec<_>>());
        audit!(set, counts, Some(40), |v| v
            .iter()
            .map(|x| x.id)
            .collect::<Vec<_>>());
        audit!(plus_set, counts, Some(40), |v| v
            .iter()
            .map(|x| x.id)
            .collect::<Vec<_>>());
    }
    assert_eq!(counts.live.get(), 0);
    assert_eq!(src.inspect_stats().live_blocks(), Some(0));
}

fn empty_copy<T: TryCloneIn + TryClone<Error = ReserveError>>(empty: T) {
    let target = FaultInjectingAllocator::new(domain(), NonZeroUsize::new(1));
    drop(duplicate(&empty).expect("empty copy"));
    drop(rebind(&empty, &target).expect("empty rebind"));
    assert_eq!(target.requests_seen(), 0);
}

#[test]
fn empty_owners_and_unordered_payloads_do_not_allocate_or_need_ord() {
    #[derive(Clone)]
    struct NotOrd;

    let src = FaultInjectingAllocator::new(domain(), NonZeroUsize::new(1));
    empty_copy(DomainVec::<u8, _>::new_in(&src));
    empty_copy(String::new_in(&src));
    empty_copy(VecDeque::<u8, _>::new_in(&src));
    empty_copy(LinkedList::<u8, _>::new_in(&src));
    empty_copy(BinaryHeap::<NotOrd, _>::new_in(&src));
    empty_copy(BTreeMap::<NotOrd, u8, _>::with_backend_in(&src));
    empty_copy(PlusMap::<NotOrd, u8, _>::new_in(&src));
    empty_copy(BTreeSet::<NotOrd, _>::with_backend_in(&src));
    empty_copy(PlusSet::<NotOrd, _>::new_in(&src));
    empty_copy(Box::try_new_in(NotOrd, &src).ok().expect("ZST box"));
    assert_eq!(src.requests_seen(), 0);
}

#[test]
fn zero_sized_values_keep_logical_lengths_without_zero_byte_requests() {
    let src = domain();
    let mut vec = DomainVec::new_in(&src);
    let mut deque = VecDeque::new_in(&src);
    let mut heap = BinaryHeap::new_in(&src);
    let mut list = LinkedList::new_in(&src);
    for _ in 0..5 {
        vec.try_push(()).expect("ZST");
        deque.try_push_front(()).expect("ZST");
        heap.try_push(()).expect("ZST");
        list.try_push_back(()).expect("node");
    }
    let target = FaultInjectingAllocator::new(domain(), None);
    assert_eq!(rebind(&vec, &target).expect("vec").len(), 5);
    assert_eq!(rebind(&deque, &target).expect("ring").len(), 5);
    assert_eq!(rebind(&heap, &target).expect("heap").len(), 5);
    assert_eq!(target.requests_seen(), 0);
    assert_eq!(rebind(&list, &target).expect("list").len(), 5);
    assert_eq!(target.requests_seen(), 5);
    let counts = Counts::default();
    let mut tree = BTreeMap::with_backend_in(&src);
    let mut plus = PlusMap::new_in(&src);
    let mut set = BTreeSet::with_backend_in(&src);
    let mut plus_set = PlusSet::new_in(&src);
    tree.try_insert((), ()).expect("tree");
    plus.try_insert((), ()).expect("plus");
    set.try_insert(()).expect("set");
    plus_set.try_insert(()).expect("plus-set");
    audit!(tree, counts, None, |v| v.len());
    audit!(plus, counts, None, |v| v.len());
    audit!(set, counts, None, |v| v.len());
    audit!(plus_set, counts, None, |v| v.len());
}

struct Switch<'a> {
    current: &'a ModelAllocator,
    next: &'a ModelAllocator,
}

impl Clone for Switch<'_> {
    fn clone(&self) -> Self {
        Self {
            current: self.next,
            next: self.next,
        }
    }
}

// SAFETY: Each handle delegates to one fixed domain. Cloning only changes the new handle.
unsafe impl Allocate for Switch<'_> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.current.try_allocate(goal)
    }
}

// SAFETY: Live storage is always released through the handle that allocated it.
unsafe impl Release for Switch<'_> {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: Both arguments are forwarded unchanged to the original domain.
        unsafe { self.current.release(current) }
    }
}

#[test]
fn cloned_handle_can_select_another_domain_and_borrowed_rebinding_does_not_require_clone() {
    let src = domain();
    let dst = domain();
    let mut values = DomainVec::new_in(Switch {
        current: &src,
        next: &dst,
    });
    values.try_push(7).expect("value");
    let copy = duplicate(&values).expect("copy");
    assert_eq!(dst.inspect_stats().live_blocks(), Some(1));
    drop(values);
    assert_eq!(src.inspect_stats().live_blocks(), Some(0));
    assert_eq!(copy.as_slice(), &[7]);
    drop(copy);
    assert_eq!(dst.inspect_stats().live_blocks(), Some(0));

    let mut owned = DomainVec::new_in(domain());
    owned.try_push(11).expect("value");
    let dyn_handle: &dyn Release = &dst;
    let rebound = rebind(&owned, dyn_handle).expect("dynamic handle");
    drop(owned);
    assert_eq!(rebound.as_slice(), &[11]);
    drop(rebound);
    assert_eq!(dst.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn nested_copy_preserves_outer_and_element_errors_and_drops_the_prefix() {
    let src = domain();
    let dst = domain();
    let fail_inner = FaultInjectingAllocator::new(&dst, NonZeroUsize::new(2));
    let inner_handle: &dyn Release = &fail_inner;
    let source: &dyn Release = &src;
    let mut outer = DomainVec::new_in(&src);
    for id in 0..3 {
        let mut inner = DomainVec::new_in(source);
        inner.try_push(id).expect("element");
        assert!(outer.try_push(inner).is_ok());
    }
    let calls = Cell::new(0);
    let fail_outer = FaultInjectingAllocator::new(&dst, NonZeroUsize::new(1));
    let failed = outer.try_map_with_policy_in(&fail_outer, ReservePolicy::known(), |item| {
        calls.set(calls.get() + 1);
        item.try_clone()
    });
    assert!(matches!(
        failed,
        Err(MapBuildError::Reserve(ReserveError::Alloc(_)))
    ));
    assert_eq!(calls.get(), 0);
    let failed = outer.try_map_with_policy_in(&dst, ReservePolicy::known(), |item| {
        rebind(item, inner_handle)
    });
    assert!(matches!(
        failed,
        Err(MapBuildError::Element {
            index: 1,
            cause: ReserveError::Alloc(_),
        })
    ));
    assert_eq!(dst.inspect_stats().live_blocks(), Some(0));
    assert_eq!(outer.iter().map(|v| v[0]).collect::<Vec<_>>(), [0, 1, 2]);
}
