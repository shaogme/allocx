use core::mem::size_of;
use std::vec::Vec;

use allocx::{
    boxed::Box as AllocxBox,
    classes::{InspectableRelease, SizeClass, SizeClasses},
    core::Trim,
    slab::{Slab, SlabOptions},
};

use crate::common::{Harness, SystemAllocator};

struct AllocatorSensitivityMetrics {
    allocations: usize,
    pages: usize,
    slots_per_page: usize,
    summary_levels: u32,
    directory_bytes: usize,
    page_bytes: usize,
    payload_bytes: usize,
    slot_slack_bytes: usize,
    unused_slot_bytes: usize,
    page_metadata_padding_bytes: usize,
    retained_bytes_after_release: usize,
    bytes_released_by_trim: usize,
    retained_bytes_after_trim: usize,
}

pub(crate) struct AllocatorProfile;

impl AllocatorProfile {
    pub(crate) fn run(harness: &Harness) {
        const SLOT_BYTES: usize = 64;
        const PAGE_BYTES: usize = 4_096;
        let count = harness.cache_items().min(512);
        let (metrics, allocations) =
            harness.profile("profile/allocator/slab-classes-box-u32", || {
                let mut page_upstream = SystemAllocator::new();
                let mut slab = Slab::try_new_in(
                    &mut page_upstream,
                    SlabOptions {
                        slot_size: SLOT_BYTES,
                        slot_align: 16,
                        slab_size: PAGE_BYTES,
                    },
                )
                .unwrap_or_else(|_| panic!("Slab benchmark setup failed"));
                let usage = slab.metadata_usage();
                let slots_per_page = usage.page.slots();
                let pages = count.div_ceil(slots_per_page);
                let page_bytes = pages.saturating_mul(PAGE_BYTES);
                let payload_bytes = count.saturating_mul(size_of::<u32>());
                let unused_slots = pages.saturating_mul(slots_per_page).saturating_sub(count);
                let page_payload_bytes = slots_per_page.saturating_mul(SLOT_BYTES);
                {
                    let mut large_allocator = SystemAllocator::new();
                    // SAFETY: Slab pages and large blocks are independent live allocations from System;
                    // the slab keeps each page alive while any class slot within it is allocated.
                    let classes = unsafe {
                        SizeClasses::try_new(
                            [SizeClass {
                                slot_size: SLOT_BYTES,
                                slot_align: 16,
                                allocator: &mut slab as &mut (dyn InspectableRelease + Send),
                            }],
                            &mut large_allocator as &mut (dyn InspectableRelease + Send),
                        )
                    }
                    .unwrap_or_else(|_| panic!("SizeClasses benchmark setup failed"));
                    let mut values = Vec::with_capacity(count);
                    for value in 0..count as u32 {
                        values.push(
                            AllocxBox::try_new_in(value, &classes)
                                .unwrap_or_else(|_| panic!("Slab/Classes Box allocation failed")),
                        );
                    }
                    drop(values);
                }
                let retained_bytes_after_release = slab.metadata_usage().retained_bytes;
                let bytes_released_by_trim = match slab.try_trim(usize::MAX) {
                    Ok(report) => report.bytes_released(),
                    Err(_) => panic!("Slab trim benchmark failed"),
                };
                let retained_bytes_after_trim = slab.metadata_usage().retained_bytes;
                AllocatorSensitivityMetrics {
                    allocations: count,
                    pages,
                    slots_per_page,
                    summary_levels: usage.page.summary_levels(),
                    directory_bytes: usage.directory.size(),
                    page_bytes,
                    payload_bytes,
                    slot_slack_bytes: count.saturating_mul(SLOT_BYTES - size_of::<u32>()),
                    unused_slot_bytes: unused_slots.saturating_mul(SLOT_BYTES),
                    page_metadata_padding_bytes: pages
                        .saturating_mul(PAGE_BYTES.saturating_sub(page_payload_bytes)),
                    retained_bytes_after_release,
                    bytes_released_by_trim,
                    retained_bytes_after_trim,
                }
            });
        println!(
            "profile-allocator,slab-classes-box-u32,allocator=Slab+SizeClasses,boxed_values={},page_count={},slots_per_page={},page_bytes={},class_requested_bytes={},slot_slack_bytes={},unused_slot_bytes={},page_metadata_padding_bytes={},retained_page_bytes_after_release={},bytes_returned_by_trim={},retained_page_bytes_after_trim={},summary_levels={},directory_bytes={},{}",
            metrics.allocations,
            metrics.pages,
            metrics.slots_per_page,
            metrics.page_bytes,
            metrics.payload_bytes,
            metrics.slot_slack_bytes,
            metrics.unused_slot_bytes,
            metrics.page_metadata_padding_bytes,
            metrics.retained_bytes_after_release,
            metrics.bytes_released_by_trim,
            metrics.retained_bytes_after_trim,
            metrics.summary_levels,
            metrics.directory_bytes,
            allocations.describe()
        );
    }
}
