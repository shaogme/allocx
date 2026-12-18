use std::{
    cell::Cell,
    num::NonZeroUsize,
    panic::{AssertUnwindSafe, catch_unwind},
};

use allocx_btree::{BTreeMap as OrderedBTreeMap, Classic};

use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

type BTreeMap<K, V, A> = OrderedBTreeMap<K, V, A, Classic>;

thread_local! {
    static CLONED: Cell<usize> = const { Cell::new(0) };
    static FAIL: Cell<usize> = const { Cell::new(usize::MAX) };
    static DROPPED: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

#[repr(align(64))]
#[derive(Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Key(usize);

#[derive(Debug)]
struct Value;

fn record_clone() {
    let i = CLONED.get();
    assert_ne!(i, FAIL.get(), "injected clone failure");
    CLONED.set(i + 1);
}

impl Clone for Key {
    fn clone(&self) -> Self {
        assert_eq!(CLONED.get(), self.0 * 2, "in-order key before value");
        record_clone();
        Self(self.0)
    }
}

impl Clone for Value {
    fn clone(&self) -> Self {
        assert_eq!(CLONED.get() % 2, 1);
        record_clone();
        Self
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        let (keys, values) = DROPPED.get();
        DROPPED.set((keys + 1, values));
    }
}

impl Drop for Value {
    fn drop(&mut self) {
        let (keys, values) = DROPPED.get();
        DROPPED.set((keys, values + 1));
    }
}

fn allocator() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 65_536,
        max_alignment: 64,
        max_metadata_records: 48,
    })
    .expect("model")
}

#[test]
fn every_partial_pair_and_allocation_roll_back_across_leaf_boundaries() {
    let src = allocator();
    let dst = allocator();
    for n in [15, 144] {
        let mut tree = BTreeMap::with_backend_in(&src);
        for i in 0..n {
            tree.try_insert(Key(i), Value).expect("insert");
        }
        let nodes = src.inspect_stats().live_blocks().expect("node count");
        let reset = |fail| {
            CLONED.set(0);
            DROPPED.set((0, 0));
            FAIL.set(fail);
        };
        let check = |count: usize| {
            assert_eq!(CLONED.get(), count);
            // If a value panics, the last cloned key is still a local.
            assert_eq!(DROPPED.get(), (count.div_ceil(2), count / 2));
            assert_eq!(dst.inspect_stats().live_blocks(), Some(0));
            assert_eq!(src.inspect_stats().live_blocks(), Some(nodes));
            assert!(tree.keys().map(|key| key.0).eq(0..n));
        };
        for i in 0..2 * n {
            // Sample both key/value failure at the first and last pair and
            // on both sides of leaf/promoted-key boundaries under Miri.
            if cfg!(miri)
                && !matches!(i / 2, 0 | 7 | 8 | 15 | 16 | 63 | 64 | 127 | 128)
                && i / 2 != n - 1
            {
                continue;
            }
            reset(i);
            assert!(catch_unwind(AssertUnwindSafe(|| tree.try_clone_in(&dst))).is_err());
            check(i);
        }
        for i in 1..=nodes {
            if cfg!(miri) && i > 2 && i != nodes / 2 && i != nodes {
                continue;
            }
            reset(usize::MAX);
            let fault = FaultInjectingAllocator::new(&dst, NonZeroUsize::new(i));
            assert!(tree.try_clone_in(&fault).is_err());
            assert_eq!(fault.requests_seen(), i);
            assert_eq!(CLONED.get() % 2, 0);
            check(CLONED.get());
        }
        reset(usize::MAX);
        let copy = tree.try_clone_in(&dst).expect("retry");
        assert_eq!(dst.inspect_stats().live_blocks(), Some(nodes));
        assert!(copy.keys().map(|key| key.0).eq(0..n));
        drop(copy);
        check(2 * n);
        drop(tree);
        assert_eq!(DROPPED.get(), (2 * n, 2 * n));
        assert_eq!(src.inspect_stats().live_blocks(), Some(0));
    }
}

#[test]
fn trivial_drop_still_calls_user_clone() {
    #[derive(Debug)]
    struct Counter<'a>(&'a Cell<usize>);
    impl Clone for Counter<'_> {
        fn clone(&self) -> Self {
            self.0.set(self.0.get() + 1);
            Self(self.0)
        }
    }
    let calls = Cell::new(0);
    let a = allocator();
    let mut map = BTreeMap::with_backend_in(&a);
    for i in 0..32 {
        map.try_insert(i, Counter(&calls)).expect("insert");
    }
    let copy = map.try_clone().expect("clone");
    assert_eq!(calls.get(), copy.len());
}
