#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_indexmap::{IndexMap, IndexSet};
use allocx_testkit::FaultInjectingAllocator;
use core::{hash::BuildHasherDefault, num::NonZeroUsize};
use std::{
    hash::DefaultHasher,
    panic::{AssertUnwindSafe, catch_unwind},
};

type Builder = BuildHasherDefault<DefaultHasher>;

#[test]
fn explicit_construction_and_reservation_preserve_order() {
    let mut m = IndexMap::with_capacity_and_hasher_in(1, Builder::default(), HostSystem);
    let mut s = IndexSet::with_capacity_and_hasher_in(1, Builder::default(), HostSystem);
    for k in [9, 4, 7] {
        m.insert(k, k);
        s.insert(k);
    }
    m.reserve(50);
    s.reserve(50);
    assert!(m.iter().map(|(&k, _)| k).eq([9, 4, 7]));
    assert!(s.iter().copied().eq([9, 4, 7]));
}

#[test]
fn reserve_does_not_retry_the_rejected_transaction() {
    // IndexMap reserves two blocks; reject the second and then retry via the
    // fallible entry point. Neither directory nor entry order was published.
    let a = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(2));
    let mut m = IndexMap::<u32, u32, _, _>::with_hasher_in(Builder::default(), &a);
    assert!(catch_unwind(AssertUnwindSafe(|| m.reserve(10))).is_err());
    assert_eq!(a.requests_seen(), 2);
    assert!(m.is_empty());
    m.try_reserve(10).expect("retry");
    m.insert(3, 5);
    assert_eq!(m.get_at(0), Some((&3, &5)));
}
