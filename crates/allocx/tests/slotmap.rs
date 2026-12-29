#![cfg(feature = "slotmap")]

use allocx::{
    core::{AllocatorAware, TryReserve},
    slotmap::{ReservePolicy, SlotMap},
};
use allocx_testkit::{GrantRecorder, ModelAllocator, ModelConfig};

#[test]
fn slotmap_only_facade_preserves_keys_and_reports_exact_requests() {
    let model = ModelAllocator::new(ModelConfig {
        region_bytes: 4096,
        max_alignment: 16,
        max_metadata_records: 4,
    })
    .expect("model");
    let recorder = GrantRecorder::<_, 1>::new(&model);
    let mut table = SlotMap::<u32, _>::new_in(&recorder);
    table
        .try_reserve_with(1, ReservePolicy::exact())
        .expect("exact");
    let key = table.try_insert(1).expect("reserved");
    let start = table.requested_bytes();
    TryReserve::try_reserve(&mut table, 4).expect("grow");
    assert_eq!(table.get(key), Some(&1));
    assert!(table.requested_bytes() > start);
    assert_eq!(table.requested_bytes(), table.granted_bytes());
    assert_eq!(AllocatorAware::allocator(&table).resizes(), 1);
    assert_eq!(table.remove(key), Some(1));
    assert!(!table.contains_key(key));
    drop(table);
    assert_eq!((recorder.live(), recorder.mismatches()), (0, 0));
}
