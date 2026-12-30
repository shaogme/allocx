use allocx_bench::HostSystem;
use allocx_indexmap::{IndexMap, IndexSet, Keys, SetIter, Values};
use allocx_testkit::{FaultInjectingAllocator, GrantRecorder};
use core::{
    cell::Cell,
    hash::{BuildHasherDefault, Hash, Hasher},
    iter::FusedIterator,
    num::NonZeroUsize,
};
use std::{collections::hash_map::RandomState, hash::DefaultHasher};

type Build = BuildHasherDefault<DefaultHasher>;

#[derive(Debug)]
struct Label<'a> {
    id: u8,
    serial: u8,
    hashes: &'a Cell<u32>,
}

impl Hash for Label<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hashes.set(self.hashes.get() + 1);
        self.id.hash(state);
    }
}

impl PartialEq for Label<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for Label<'_> {}

#[test]
fn ordered_set_algebra_looks_up_with_the_other_tables_builder() {
    let recorded = GrantRecorder::<_, 8>::new(HostSystem);
    let mut a = IndexSet::with_hasher_in(Build::default(), &recorded);
    let mut b = IndexSet::with_hasher_in(RandomState::new(), HostSystem);
    a.try_extend(&mut [7, 1, 9, 2].into_iter())
        .expect("valid fixture");
    b.try_extend(&mut [4, 2, 5, 1, 3].into_iter())
        .expect("valid fixture");
    assert!(a.intersection(&b).copied().eq([1, 2]));
    assert!(a.difference(&b).copied().eq([7, 9]));
    assert!(a.union(&b).rev().copied().eq([3, 5, 4, 2, 9, 1, 7]));
    assert!(!a.is_subset(&b));
    a.retain(|&key| key < 3);
    assert!(a.is_subset(&b));
    assert!(
        a.try_clone_with_hasher_in(RandomState::new(), HostSystem)
            .expect("valid fixture")
            .ordered_eq(&a)
    );
    assert!(a.try_clone().expect("valid fixture").ordered_eq(&a));
    assert!(a.drain_range(1..2).expect("valid fixture").eq([2]));
    assert!(a.drain_all().eq([1]));
    a.try_shrink_to_fit().expect("valid fixture");
    assert_eq!((recorded.live(), recorded.mismatches()), (0, 0));
}

#[test]
fn replacement_exchanges_only_the_representative_matched_by_the_single_query() {
    let hashes = Cell::new(0);
    let key = |id, serial| Label {
        id,
        serial,
        hashes: &hashes,
    };
    let mut set = IndexSet::with_hasher_in(Build::default(), HostSystem);
    assert!(set.try_replace(key(1, 7)).expect("valid fixture").is_none());
    set.try_insert(key(2, 5)).expect("valid fixture");
    let before = hashes.get();
    assert_eq!(
        set.try_replace(key(1, 9))
            .expect("valid fixture")
            .expect("valid fixture")
            .serial,
        7
    );
    assert_eq!(hashes.get() - before, 1);
    let full = set.get_full(&key(1, 0)).expect("valid fixture");
    assert_eq!((full.rank, full.item.serial), (0, 9));
    let removed = set.shift_remove_full(&key(1, 0)).expect("valid fixture");
    assert_eq!((removed.rank, removed.item.serial), (0, 9));
    let removed = set.swap_remove_full(&key(2, 0)).expect("valid fixture");
    assert_eq!((removed.rank, removed.item.serial), (0, 5));
    let fault = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(2));
    let mut denied = IndexSet::with_hasher_in(Build::default(), fault);
    assert_eq!(
        denied
            .try_replace(key(4, 19))
            .expect_err("rejected fixture")
            .into_value()
            .serial,
        19
    );
    assert!(denied.is_empty());
}

#[test]
fn projections_forward_exact_rank_skips_and_do_not_expose_cached_hashes() {
    struct NotDebugOrClone;
    fn empty<I: Default + DoubleEndedIterator + ExactSizeIterator + FusedIterator + Clone>() {
        let mut i = I::default().clone();
        assert!(i.next_back().is_none());
        assert_eq!(i.len(), 0);
    }
    empty::<Keys<'_, NotDebugOrClone, NotDebugOrClone>>();
    empty::<Values<'_, NotDebugOrClone, NotDebugOrClone>>();
    empty::<SetIter<'_, NotDebugOrClone>>();
    let mut map = IndexMap::with_hasher_in(Build::default(), HostSystem);
    map.try_extend(&mut (0..8).map(|n| (n, n + 10)))
        .expect("valid fixture");
    let mut keys = map.keys();
    assert_eq!(keys.nth(2), Some(&2));
    assert_eq!(keys.nth_back(1), Some(&6));
    assert_eq!(format!("{keys:?}"), "[3, 4, 5]");
    assert_eq!(keys.clone().copied().sum::<i32>(), 12);
    assert_eq!(keys.last(), Some(&5));
    let mut values = map.values_mut();
    *values.nth(3).expect("valid fixture") += 100;
    *values.nth_back(2).expect("valid fixture") = 0;
    assert_eq!(format!("{values:?}"), "[14]");
    assert_eq!(values.rfold(1, |n, v| n + *v), 15);
    assert_eq!(
        map.values().copied().collect::<Vec<_>>(),
        [10, 11, 12, 113, 14, 0, 16, 17]
    );
}

#[test]
fn counting_an_owned_iterator_drops_every_unyielded_value_and_returns_the_ticket() {
    struct Watched<'a>(&'a Cell<usize>);
    impl Drop for Watched<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }
    let a = GrantRecorder::<_, 8>::new(HostSystem);
    let dropped = Cell::new(0);
    let mut map = IndexMap::with_hasher_in(Build::default(), &a);
    map.try_extend(&mut (0..12).map(|i| (i, Watched(&dropped))))
        .map_err(|e| e.error())
        .expect("valid fixture");
    let mut iter = map.into_iter();
    drop(iter.next_back());
    assert_eq!(format!("{iter:?}"), "IntoIter { remaining: 11 }");
    assert_eq!(iter.count(), 11);
    assert_eq!(dropped.get(), 12);
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}
