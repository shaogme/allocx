use allocx_bench::HostSystem;
use allocx_testkit::FaultInjectingAllocator;
use core::{cell::Cell, hash::BuildHasherDefault, num::NonZeroUsize};
use std::{hash::DefaultHasher, thread_local};

use crate::IndexMap;

thread_local! {
    static REFILLED: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn count_refilled(rows: usize) {
    REFILLED.update(|total| total + rows);
}

#[test]
fn candidate_directory_is_not_refilled_until_entry_renewal_succeeds() {
    let injector = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(4));
    let mut map = IndexMap::try_with_capacity_and_hasher_in(
        14,
        BuildHasherDefault::<DefaultHasher>::default(),
        &injector,
    )
    .unwrap();
    for key in 0_u32..14 {
        map.try_insert(key, key + 1).unwrap();
    }
    REFILLED.set(0);
    let stats = map.storage_stats();
    assert!(map.try_reserve(1).is_err());
    assert_eq!(REFILLED.get(), 0);
    assert_eq!(map.storage_stats(), stats);
    assert_eq!(injector.requests_seen(), 4);
    map.try_reserve(1).unwrap();
    assert_eq!(REFILLED.get(), 14);
}
