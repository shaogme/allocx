#![cfg(all(
    feature = "buddy",
    feature = "buffer",
    feature = "slab",
    feature = "classes",
    feature = "quota",
    feature = "vec",
    feature = "btree",
    feature = "box"
))]

use core::mem::MaybeUninit;

use allocx::{
    boxed::Box,
    btree::BTreeMap,
    buddy::{Buddy, BuddyOptions, Geometry, Inline4K},
    buffer::BufferSource,
    classes::{SizeClass, SizeClasses},
    core::Release,
    quota::{Quota, QuotaLimits},
    slab::{Slab, SlabOptions},
    vec::Vec,
};

#[repr(align(4096))]
struct AlignedStorage([MaybeUninit<u8>; 4096]);

#[repr(align(256))]
struct OverAligned(u8);

#[repr(align(512))]
struct AlignedZst;

#[test]
fn collections_use_m3_composition_and_release_all_live_requests() {
    let mut page_storage = AlignedStorage([const { MaybeUninit::uninit() }; 4096]);
    let mut large_storage = AlignedStorage([const { MaybeUninit::uninit() }; 4096]);
    let page_buddy = Buddy::try_new_in(
        BufferSource::new(&mut page_storage.0),
        Geometry::try_new(
            BuddyOptions {
                root_order: 12,
                min_order: 4,
            },
            1,
        )
        .expect("geometry"),
        Inline4K::new(),
    )
    .unwrap_or_else(|error| panic!("page buddy must initialize: {}", error.alloc_error()));
    let mut slab = Slab::try_new_in(
        &page_buddy,
        SlabOptions {
            slot_size: 64,
            slot_align: 16,
            slab_size: 256,
        },
    )
    .unwrap_or_else(|error| panic!("class slab must initialize: {}", error.alloc_error()));
    let usage = slab.metadata_usage();
    assert_eq!(usage.external_bytes, 0);
    assert_eq!(usage.limit, 16);
    assert_eq!(usage.page.summary_levels(), 0);
    assert_eq!(usage.page.slots(), 3);
    let mut large_buddy = Buddy::try_new_in(
        BufferSource::new(&mut large_storage.0),
        Geometry::try_new(
            BuddyOptions {
                root_order: 12,
                min_order: 4,
            },
            1,
        )
        .expect("geometry"),
        Inline4K::new(),
    )
    .unwrap_or_else(|error| panic!("large buddy must initialize: {}", error.alloc_error()));
    // SAFETY: The page and large-object backends use separate caller-owned storage ranges.
    let classes = unsafe {
        SizeClasses::try_new(
            [SizeClass {
                slot_size: 64,
                slot_align: 16,
                allocator: &mut slab as &mut dyn Release,
            }],
            &mut large_buddy as &mut dyn Release,
        )
    }
    .unwrap_or_else(|_| panic!("the fixed class table must be valid"));
    let quota = Quota::new(classes, QuotaLimits::new(usize::MAX, usize::MAX));

    let mut values = Vec::new_in(&quota);
    for value in 0..32_u32 {
        assert!(values.try_push(value).is_ok());
    }
    assert!(quota.stats().live_blocks() > 0);
    drop(values);
    assert_eq!(quota.stats().live_blocks(), 0);

    let mut tree = BTreeMap::new_in(&quota);
    for key in 0..48_u32 {
        assert!(tree.try_insert(key, key * 3).is_ok());
    }
    assert_eq!(tree.get(&17), Some(&51));
    tree.try_entry(17)
        .expect("existing key")
        .and_modify(|value| *value += 1);
    assert_eq!(tree.get(&17), Some(&52));
    #[cfg(feature = "panic-api")]
    {
        assert_eq!(*tree.try_entry(17).expect("existing key").or_default(), 52);
        assert_eq!(tree[&17], 52);
    }
    assert!(quota.stats().live_blocks() > 0);
    drop(tree);
    assert_eq!(quota.stats().live_blocks(), 0);

    let boxed = Box::try_new_in(OverAligned(0xA5), &quota)
        .unwrap_or_else(|_| panic!("the large backend must accept an over-aligned value"));
    assert_eq!(boxed.0, 0xA5);
    assert!(quota.stats().live_blocks() > 0);
    drop(boxed);
    assert_eq!(quota.stats().live_blocks(), 0);

    let mut zero_sized_values = Vec::new_in(&quota);
    assert!(zero_sized_values.try_push(AlignedZst).is_ok());
    let zero_sized_box = Box::try_new_in(AlignedZst, &quota)
        .unwrap_or_else(|_| panic!("a zero-sized value must not need byte storage"));
    assert_eq!(quota.stats().live_blocks(), 0);
    drop(zero_sized_box);
    drop(zero_sized_values);
    assert_eq!(quota.stats().live_blocks(), 0);
}
