#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_hash::{Backend, Entry, HashMap, HashSet, Swiss};
use allocx_testkit::FaultInjectingAllocator;
use core::{cell::Cell, hash::BuildHasherDefault, num::NonZeroUsize};
use std::{
    hash::DefaultHasher,
    panic::{AssertUnwindSafe, catch_unwind},
    thread::panicking,
};

#[cfg(feature = "tpht-chained")]
use allocx_hash::TphtChained;

type Builder = BuildHasherDefault<DefaultHasher>;

fn check<B: Backend<u64>>() {
    let mut m = HashMap::<u64, u32, _, _, B>::with_capacity_and_hasher_in(
        8,
        Builder::default(),
        HostSystem,
    );
    m.reserve(9);
    let Entry::Vacant(v) = m.entry(4) else {
        panic!("expected vacancy")
    };
    *v.insert(5) += 1;
    assert_eq!(
        m.entry(4).or_insert_with(|| panic!("occupied callback")),
        &6
    );
    m.shrink_to_fit();
    assert_eq!(m.get(&4), Some(&6));
    let mut s =
        HashSet::<u64, _, _, B>::with_capacity_and_hasher_in(3, Builder::default(), HostSystem);
    s.reserve(12);
    s.insert(9);
    s.shrink_to_fit();
    assert!(s.contains(&9));
    let failure = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let mut empty = HashMap::<u64, u32, _, _, B>::with_hasher_in(Builder::default(), &failure);
    let error = catch_unwind(AssertUnwindSafe(|| {
        let Entry::Vacant(v) = empty.entry(99) else {
            panic!("expected vacancy")
        };
        v.insert(10);
    }))
    .expect_err("injected failure");
    let message = error.downcast_ref::<String>().expect("formatted report");
    assert!(message.contains("HashMap::VacantEntry::insert: allocation"));
    let error = catch_unwind(AssertUnwindSafe(|| empty[&99])).expect_err("absent key");
    let message = error.downcast_ref::<String>().expect("formatted report");
    assert!(message.contains("HashMap::index: missing-key"));
    assert!(empty.is_empty());
    assert_eq!(failure.requests_seen(), 1);
}

#[test]
fn swiss_uses_one_vacant_token_and_retains_the_elected_builder() {
    check::<Swiss>();
}

#[cfg(feature = "tpht-chained")]
#[test]
fn chained_uses_its_own_entry_and_reservation_paths() {
    check::<TphtChained>();
}

struct DropProbe<'a> {
    clean_drops: &'a Cell<usize>,
    user_panic: bool,
}

impl Drop for DropProbe<'_> {
    fn drop(&mut self) {
        // Distinguish a user destructor that runs before reporting from one
        // already running during unwind, without aborting this test process.
        if !panicking() {
            self.clean_drops.set(self.clean_drops.get() + 1);
            assert!(!self.user_panic, "user-drop");
        }
    }
}

#[test]
fn extend_drops_reject_and_tail_before_panicking_without_polling_tail() {
    let clean = Cell::new(0);
    let polls = Cell::new(0);
    let input = [1_u64, 2, 3].map(|key| {
        (
            key,
            DropProbe {
                clean_drops: &clean,
                user_panic: false,
            },
        )
    });
    let failure = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let mut map = HashMap::<_, _, _, _>::with_hasher_in(Builder::default(), &failure);
    let error = catch_unwind(AssertUnwindSafe(|| {
        map.extend(input.into_iter().inspect(|_| polls.set(polls.get() + 1)))
    }))
    .expect_err("reject first allocation");
    let message = error.downcast_ref::<String>().expect("formatted report");
    assert!(message.contains("HashMap::extend: allocation") && message.contains("exhausted"));
    assert_eq!(polls.get(), 1);
    assert_eq!(clean.get(), 3);
    assert_eq!(failure.requests_seen(), 1);
    assert!(map.is_empty());
}

#[test]
fn user_drop_wins_over_library_panic_in_a_lazy_entry() {
    let clean = Cell::new(0);
    let calls = Cell::new(0);
    let failure = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let mut map = HashMap::<u64, _, _, _>::with_hasher_in(Builder::default(), &failure);
    let error = catch_unwind(AssertUnwindSafe(|| {
        map.entry(7).or_insert_with(|| {
            calls.set(calls.get() + 1);
            DropProbe {
                clean_drops: &clean,
                user_panic: true,
            }
        });
    }))
    .expect_err("user destructor");
    assert_eq!(error.downcast_ref::<&str>(), Some(&"user-drop"));
    assert_eq!(calls.get(), 1);
    assert_eq!(clean.get(), 1);
    assert_eq!(failure.requests_seen(), 1);
    assert!(map.is_empty());
}
