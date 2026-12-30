use allocx_bench::HostSystem;
use allocx_core::AllocError;
use allocx_indexmap::{Entry, Equivalent, IndexMap, Ranked};
use allocx_testkit::FaultInjectingAllocator;
use core::{
    cell::Cell,
    hash::{BuildHasher, BuildHasherDefault, Hash, Hasher},
    num::NonZeroUsize,
};
use std::{
    hash::DefaultHasher,
    panic::{AssertUnwindSafe, catch_unwind},
};

type Builder = BuildHasherDefault<DefaultHasher>;

#[derive(Debug, PartialEq, Eq, Hash)]
struct Person(String, u32);

#[derive(Hash)]
struct View<'a>(&'a str, u32);

impl Equivalent<Person> for View<'_> {
    fn equivalent(&self, key: &Person) -> bool {
        self.0 == key.0 && self.1 == key.1
    }
}

#[test]
fn local_composite_view_projects_and_removes_without_building_a_key() {
    let mut table = IndexMap::with_hasher_in(Builder::default(), HostSystem);
    for (name, n) in [("green", 3), ("red", 2), ("blue", 1)] {
        table
            .try_insert(Person(name.into(), n), n + 7)
            .expect("initial composite key");
    }
    let q = View("red", 2);
    let matched = table.get_full_mut(&q).expect("borrowed composite view");
    assert_eq!((matched.rank, matched.item.0.0.as_str()), (1, "red"));
    *matched.item.1 = 17;
    assert_eq!(table.get(&q), Some(&17));
    assert_eq!(
        table.swap_remove_full(&q),
        Some(Ranked {
            rank: 1,
            item: (Person("red".into(), 2), 17)
        })
    );
    let blue = table
        .shift_remove_full(&View("blue", 1))
        .expect("remove blue");
    assert_eq!(blue.rank, 1);
    assert_eq!(
        table
            .get_full(&View("green", 3))
            .expect("remaining green")
            .item
            .1,
        &10
    );
    let len = table.len();
    assert_eq!(
        table
            .swap_ranks(len + 1, len)
            .expect_err("out-of-bounds rank")
            .rank,
        len + 1
    );
    assert_eq!(
        table
            .swap_ranks(len, len)
            .expect_err("out-of-bounds rank")
            .rank,
        len
    );
}

#[test]
fn a_prepared_entry_keeps_the_representative_and_never_retries_a_refusal() {
    let a = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(2));
    let mut m = IndexMap::with_hasher_in(Builder::default(), &a);
    let fail = m
        .try_entry(String::from("next"))
        .err()
        .expect("rejected input");
    assert_eq!(fail.error(), AllocError::exhausted().into());
    assert_eq!(fail.into_value(), "next");
    assert_eq!(a.requests_seen(), 2);
    assert!(m.is_empty());
    let vacancy = match m
        .try_entry(String::from("next"))
        .expect("retry prepares storage")
    {
        Entry::Vacant(v) => v,
        Entry::Occupied(_) => panic!("empty map"),
    };
    assert_eq!(vacancy.rank(), 0);
    assert_eq!(vacancy.into_key(), "next");
    assert_eq!(m.len(), 0);
    let calls = a.requests_seen();
    let key = String::from("next");
    let input_address = key.as_ptr();
    if let Entry::Vacant(v) = m.try_entry(key).expect("prepare reused vacancy") {
        *v.insert(13) += 1;
    }
    assert_eq!(a.requests_seen(), calls);
    let occupied = match m
        .try_entry(String::from("next"))
        .expect("lookup installed key")
    {
        Entry::Occupied(o) => o,
        Entry::Vacant(_) => panic!("already installed"),
    };
    assert_eq!(occupied.rank(), 0);
    assert_eq!(occupied.key().as_ptr(), input_address);
    assert_eq!(occupied.get(), &14);
    let unused = occupied.into_input_key();
    assert_ne!(unused.as_ptr(), input_address);
    assert_eq!(
        m.get_at(0).expect("original rank").0.as_ptr(),
        input_address
    );
}

struct Seed(u64);

impl BuildHasher for Seed {
    type Hasher = DefaultHasher;

    fn build_hasher(&self) -> Self::Hasher {
        let mut h = DefaultHasher::new();
        h.write_u64(self.0);
        h
    }
}

#[derive(Debug)]
struct Payload<'a> {
    clones: &'a Cell<usize>,
    drops: &'a Cell<usize>,
    fail: bool,
}

impl Clone for Payload<'_> {
    fn clone(&self) -> Self {
        assert!(!self.fail, "clone fault");
        self.clones.set(self.clones.get() + 1);
        Self { ..*self }
    }
}

impl Drop for Payload<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

#[test]
fn new_builder_rehashes_and_failed_clone_cleans_just_the_built_prefix() {
    let (clones, drops) = (Cell::new(0), Cell::new(0));
    let mut m = IndexMap::with_hasher_in(Seed(1), HostSystem);
    for rank in 0..4 {
        m.try_insert(
            rank,
            Payload {
                clones: &clones,
                drops: &drops,
                fail: rank == 2,
            },
        )
        .expect("initialize clone source");
    }
    let a = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    assert!(m.try_clone_with_hasher_in(Seed(2), &a).is_err());
    assert_eq!((clones.get(), drops.get()), (0, 0));
    assert!(
        catch_unwind(AssertUnwindSafe(
            || m.try_clone_with_hasher_in(Seed(2), HostSystem)
        ))
        .is_err()
    );
    assert_eq!((clones.get(), drops.get()), (2, 2));
    assert_eq!(m.get_full(&2).expect("source preserved").rank, 2);
    m.get_mut(&2).expect("third source value").fail = false;
    let second = m
        .try_clone_with_hasher_in(Seed(999), HostSystem)
        .expect("clone across seeds");
    assert_eq!(second.get_full(&3).expect("clone recomputed hash").rank, 3);
    drop(second);
    drop(m);
    assert_eq!((clones.get(), drops.get()), (6, 10));
}
