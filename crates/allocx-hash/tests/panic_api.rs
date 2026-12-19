#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_hash::{Backend, Entry, HashMap, HashSet, Swiss};
use allocx_testkit::FaultInjectingAllocator;
use core::{hash::BuildHasherDefault, num::NonZeroUsize};
use std::{
    hash::DefaultHasher,
    panic::{AssertUnwindSafe, catch_unwind},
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
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let Entry::Vacant(v) = empty.entry(99) else {
                panic!("expected vacancy")
            };
            v.insert(10);
        }))
        .is_err()
    );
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
