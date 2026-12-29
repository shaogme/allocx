use core::{
    mem::{MaybeUninit, align_of},
    ptr::from_ref,
};

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::AllocError;
use allocx_quota::{Quota, QuotaLimits, QuotaStats};
use allocx_slab::{Inline, Slab, SlabOptions};
use allocx_slotmap::{ExactOnly, GrantPolicy, Growth, ReservePolicy, SlotMap};
use allocx_testkit::{GrantFault, GrantRecorder, ModelAllocator, ModelConfig};

#[repr(align(65536))]
struct Storage([MaybeUninit<u8>; 65536]);

impl Storage {
    fn new() -> Self {
        Self([MaybeUninit::uninit(); 65536])
    }

    fn buddy(&mut self) -> Buddy<BufferSource<'_>, Inline64K> {
        let geometry = Geometry::try_new(
            BuddyOptions {
                root_order: 16,
                min_order: 4,
            },
            1,
        )
        .expect("single 64 KiB root");
        Buddy::try_new_in(BufferSource::new(&mut self.0), geometry, Inline64K::new())
            .expect("prepared root")
    }
}

fn unit_stride() -> usize {
    let alloc = ModelAllocator::new(ModelConfig {
        region_bytes: 512,
        max_alignment: 32,
        max_metadata_records: 2,
    })
    .expect("valid fixture operation");
    let mut table = SlotMap::<u64, _>::new_in(&alloc);
    table
        .try_reserve_with(1, ReservePolicy::exact())
        .expect("valid fixture operation");
    table.requested_bytes()
}

#[test]
fn buddy_grant_fills_past_the_request_and_failure_keeps_exact_release() {
    let mut bytes = Storage::new();
    let buddy = bytes.buddy();
    let endpoint = GrantRecorder::<_, 1>::new(&buddy);
    let mut table = SlotMap::try_with_capacity_in(3, &endpoint).expect("valid fixture operation");
    let requested = table.requested_bytes();
    let granted = table.granted_bytes();
    let count = table.usable_slot_capacity();
    assert!(granted > requested);
    assert!(count > 3);
    assert_eq!(count, granted / (requested / 3));
    let keys: Vec<_> = (0..count)
        .map(|n| {
            table
                .try_insert([n as u64; 3])
                .expect("valid fixture operation")
        })
        .collect();
    assert_eq!(table.insertion_headroom(), 0);
    assert_eq!((endpoint.generation(), endpoint.resizes()), (1, 0));

    endpoint.inject(GrantFault::Refuse(AllocError::exhausted()));
    let error = table.try_insert([99; 3]).expect_err("expected refusal");
    assert_eq!(error.error(), AllocError::exhausted().into());
    assert_eq!(error.into_value(), [99; 3]);
    assert_eq!(table.len(), count);
    assert_eq!(
        (table.requested_bytes(), table.granted_bytes()),
        (requested, granted)
    );
    assert_eq!((endpoint.generation(), endpoint.resizes()), (1, 1));
    for (n, &key) in keys.iter().enumerate() {
        assert_eq!(table.get(key), Some(&[n as u64; 3]));
    }
    assert_eq!(table.remove(keys[count - 1]), Some([(count - 1) as u64; 3]));
    assert_eq!(table.insertion_headroom(), 1);
    drop(table);
    assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
    assert_eq!(buddy.live_blocks(), 0);
}

#[test]
fn buddy_relocation_copies_history_and_values_from_beyond_request() {
    let mut bytes = Storage::new();
    let buddy = bytes.buddy();
    let endpoint = GrantRecorder::<_, 1>::new(&buddy);
    let mut table = SlotMap::try_with_capacity_in(5, &endpoint).expect("valid fixture operation");
    let capacity = table.usable_slot_capacity();
    assert!(capacity >= 7);
    let keys: Vec<_> = (0..capacity)
        .map(|n| {
            table
                .try_insert([n as u64; 3])
                .expect("valid fixture operation")
        })
        .collect();
    let old_base = from_ref(table.get(keys[0]).expect("valid fixture operation"));
    let high = keys[capacity - 1];
    assert_eq!(
        table.remove(keys[capacity - 2]),
        Some([(capacity - 2) as u64; 3])
    );
    assert_eq!(table.remove(keys[2]), Some([2; 3]));
    let old_request = table.requested_bytes();
    table.try_reserve(3).expect("valid fixture operation");
    assert_eq!(table.requested_bytes(), 2 * old_request);
    assert_ne!(
        from_ref(table.get(keys[0]).expect("valid fixture operation")),
        old_base
    );
    assert_eq!(table.get(high), Some(&[(capacity - 1) as u64; 3]));
    assert!(table.insertion_headroom() >= 3);
    let a = table.try_insert([90; 3]).expect("valid fixture operation");
    let b = table.try_insert([91; 3]).expect("valid fixture operation");
    assert!(!keys.contains(&a));
    assert!(!keys.contains(&b));
    assert_eq!(
        table.insertion_headroom(),
        table.usable_slot_capacity() - capacity
    );
    assert!(table.get(keys[capacity - 2]).is_none());
    assert!(table.get(keys[2]).is_none());
    assert_eq!(endpoint.resizes(), 1);
    drop(table);
    assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
    assert_eq!(buddy.live_blocks(), 0);
}

#[test]
fn slab_uses_complete_slots_and_ignores_even_authorized_partial_tails() {
    let stride = unit_stride();
    let mut bytes = Storage::new();
    let buddy = bytes.buddy();
    for extra_slots in [0, 1] {
        let slot_size = (extra_slots + 1) * stride + 1;
        let slab = Slab::try_indexed_in(
            &buddy,
            SlabOptions {
                slot_size,
                slot_align: align_of::<u64>().max(align_of::<u32>()),
                slab_size: 256,
            },
            Inline::<1>::new(),
        )
        .expect("valid fixture operation");
        let endpoint = GrantRecorder::<_, 1>::new(&slab);
        let mut table =
            SlotMap::try_with_capacity_in(1, &endpoint).expect("valid fixture operation");
        assert_eq!(table.requested_bytes(), stride);
        assert_eq!(table.granted_bytes(), slot_size);
        assert_eq!(table.usable_slot_capacity(), extra_slots + 1);
        for n in 0..=extra_slots {
            let key = table.try_insert(n as u64).expect("valid fixture operation");
            assert_eq!(table.get(key), Some(&(n as u64)));
        }
        assert_eq!(table.insertion_headroom(), 0);
        assert_eq!(endpoint.resizes(), 0);
        let error = table.try_insert(17).expect_err("expected refusal");
        assert_eq!(error.error(), AllocError::unsupported_layout().into());
        assert_eq!(error.into_value(), 17);
        assert_eq!(table.granted_bytes(), slot_size);
        drop(table);
        assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
    }
    assert_eq!(buddy.live_blocks(), 0);
}

#[test]
fn quota_request_and_access_ceilings_are_independent() {
    let stride = unit_stride();
    let mut bytes = Storage::new();
    let buddy = bytes.buddy();
    let slab = Slab::try_indexed_in(
        &buddy,
        SlabOptions {
            slot_size: 2 * stride + 1,
            slot_align: align_of::<u64>().max(align_of::<u32>()),
            slab_size: 256,
        },
        Inline::<1>::new(),
    )
    .expect("valid fixture operation");
    for limits in [(stride, 8 * stride), (8 * stride, 2 * stride + 1)] {
        let quota = Quota::with_access_limit(&slab, QuotaLimits::new(limits.0, 1), limits.1);
        let endpoint = GrantRecorder::<_, 1>::new(&quota);
        let mut table =
            SlotMap::try_with_capacity_in(1, &endpoint).expect("valid fixture operation");
        let a = table.try_insert(1_u64).expect("valid fixture operation");
        let b = table.try_insert(2_u64).expect("valid fixture operation");
        let before = quota.stats();
        assert_eq!(before.live_requested_bytes(), stride);
        assert_eq!(before.live_accessible_bytes(), 2 * stride + 1);
        let error = table.try_insert(3).expect_err("expected refusal");
        assert_eq!(error.error(), AllocError::quota_exceeded().into());
        assert_eq!(error.into_value(), 3);
        assert_eq!(table.get(a), Some(&1));
        assert_eq!(table.get(b), Some(&2));
        assert_eq!(
            quota.stats().live_requested_bytes(),
            before.live_requested_bytes()
        );
        assert_eq!(
            quota.stats().live_accessible_bytes(),
            before.live_accessible_bytes()
        );
        drop(table);
        assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
        assert_eq!(quota.stats(), QuotaStats::default());
    }
}

#[test]
fn exact_adapter_and_bounded_issuance_do_not_claim_backends_physical_slack() {
    let mut bytes = Storage::new();
    let buddy = bytes.buddy();
    let endpoint = GrantRecorder::<_, 1>::new(&buddy);
    {
        let mut map = SlotMap::<[u64; 3], _>::try_with_capacity_in(3, ExactOnly::new(&endpoint))
            .expect("valid fixture operation");
        assert_eq!(map.requested_bytes(), map.granted_bytes());
        assert_eq!(map.usable_slot_capacity(), 3);
        for _ in 0..3 {
            map.try_insert([0; 3]).expect("valid fixture operation");
        }
        assert_eq!(map.insertion_headroom(), 0);
        assert_eq!(endpoint.resizes(), 0);
        assert_eq!(
            endpoint
                .last_goal()
                .expect("valid fixture operation")
                .ceiling(),
            map.requested_bytes()
        );
    }
    {
        let mut map = SlotMap::<u64, _>::new_in(&endpoint);
        let stride = unit_stride();
        let limit = 3 * stride + 1;
        map.try_reserve_with(
            3,
            ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: limit }),
        )
        .expect("valid fixture operation");
        assert_eq!(map.requested_bytes(), 3 * stride);
        assert!(map.granted_bytes() <= limit);
        assert_eq!(map.usable_slot_capacity(), 3);
        assert_eq!(
            endpoint
                .last_goal()
                .expect("valid fixture operation")
                .ceiling(),
            limit
        );
    }
    assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
    assert_eq!(buddy.live_blocks(), 0);
}

#[cfg(feature = "panic-api")]
#[test]
fn panic_conveniences_use_the_same_buddy_grant_and_exact_release() {
    let mut storage = Storage::new();
    let buddy = storage.buddy();
    let port = GrantRecorder::<_, 1>::new(&buddy);
    let mut t = SlotMap::<[u64; 3], _>::with_capacity_in(3, &port);
    let requested = t.requested_bytes();
    assert!(t.granted_bytes() > requested);
    let capacity = t.usable_slot_capacity();
    t.reserve(capacity);
    for i in 0..capacity {
        let k = t.insert([i as u64; 3]);
        assert_eq!(t.get(k), Some(&[i as u64; 3]));
    }
    assert_eq!((port.generation(), port.resizes()), (1, 0));
    assert_eq!(t.requested_bytes(), requested);
    drop(t);
    assert_eq!((port.live(), port.mismatches()), (0, 0));
    assert_eq!(buddy.live_blocks(), 0);
}
