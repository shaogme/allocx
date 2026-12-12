use std::{alloc::Layout, slice::from_raw_parts};

use allocx_cache::{Cache, CacheClass};
use allocx_core::{AllocError, AllocRequest, Allocate, InspectOutput, Release, ResizeRange, Trim};
use allocx_testkit::{InspectStatsExt, ModelAllocator, ModelConfig};

fn request(size: usize, align: usize) -> AllocRequest {
    let layout =
        Layout::from_size_align(size, align).unwrap_or_else(|_| panic!("valid test layout"));
    AllocRequest::try_new(layout).unwrap_or_else(|_| panic!("nonzero test request"))
}

fn classes() -> [CacheClass; 2] {
    [
        CacheClass::try_new(
            Layout::from_size_align(16, 8).unwrap_or_else(|_| panic!("valid class layout")),
        )
        .unwrap_or_else(|_| panic!("class request must be valid")),
        CacheClass::try_new(
            Layout::from_size_align(32, 16).unwrap_or_else(|_| panic!("valid class layout")),
        )
        .unwrap_or_else(|_| panic!("class request must be valid")),
    ]
}

fn model() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 128,
        max_alignment: 16,
        max_metadata_records: 8,
    })
    .unwrap_or_else(|error| panic!("model fixture creation failed: {error}"))
}

#[test]
fn fixed_classes_reuse_normalized_blocks_and_trim_only_cache_owned_blocks() {
    let upstream = model();
    let mut cache = Cache::<_, 2, 2>::try_new_in(upstream, classes())
        .unwrap_or_else(|_| panic!("ordered cache classes must be accepted"));
    let client_request = request(8, 8);
    let first = cache
        .try_allocate(client_request)
        .unwrap_or_else(|error| panic!("cache miss must allocate upstream: {error}"));
    // SAFETY: The block is uniquely owned and exactly covered by the client request.
    unsafe { cache.release(first, client_request) };
    assert_eq!(cache.cached_blocks(), 1);
    assert_eq!(
        cache.upstream().inspect_stats().live_requested_bytes(),
        Some(16)
    );

    let second = cache
        .try_allocate(client_request)
        .unwrap_or_else(|error| panic!("cached block must satisfy its class: {error}"));
    assert_eq!(first, second);
    // SAFETY: The reused pointer is again uniquely owned by this request.
    unsafe { cache.release(second, client_request) };
    let report = cache
        .try_trim(1)
        .unwrap_or_else(|error| panic!("cache blocks must trim cleanly: {error:?}"));
    assert_eq!(report.bytes_released(), 16);
    assert_eq!(report.blocks_released(), 1);
    assert_eq!(cache.cached_blocks(), 0);
    assert_eq!(cache.upstream().inspect_stats().live_blocks(), Some(0));
}

#[test]
fn resize_uses_cache_ownership_for_old_and_new_class_blocks() {
    let mut cache = Cache::<_, 2, 2>::try_new_in(model(), classes())
        .unwrap_or_else(|_| panic!("ordered cache classes must be accepted"));
    let old = request(8, 8);
    let new = request(24, 8);
    let pointer = cache
        .try_allocate(old)
        .unwrap_or_else(|error| panic!("initial class allocation failed: {error}"));
    // SAFETY: The allocation covers eight writable bytes uniquely owned by this test.
    unsafe { pointer.as_ptr().write_bytes(0x5A, 8) };
    // SAFETY: Cache reconstructs the old 16-byte and new 32-byte upstream requests.
    let ranges = [ResizeRange {
        source_offset: 0,
        destination_offset: 0,
        len: 8,
    }];
    let resized = unsafe { cache.try_resize(pointer, old, new, &ranges) }
        .unwrap_or_else(|error| panic!("normalized resize failed: {error}"));
    // SAFETY: The successful resize preserved the initialized prefix of the new live block.
    assert!(
        unsafe { from_raw_parts(resized.as_ptr(), 8) }
            .iter()
            .all(|byte| *byte == 0x5A)
    );
    // SAFETY: Release uses the new request to reconstruct the normalized 32-byte owner request.
    unsafe { cache.release(resized, new) };
    assert_eq!(cache.cached_blocks(), 2);

    let mut nodes = [None; 2];
    let mut counters = [None; 4];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    let report = output.capture(&cache);
    assert_eq!(report.nodes_written(), 2);
    assert_eq!(
        output
            .nodes()
            .first()
            .and_then(Option::as_ref)
            .map(|node| node.stats().retained_bytes()),
        Some(Some(48))
    );
    let class_counter = output
        .counters()
        .iter()
        .filter_map(Option::as_ref)
        .find(|counter| {
            counter.name() == "allocx-cache::cached_blocks" && counter.instance_index() == Some(1)
        });
    assert_eq!(class_counter.map(|counter| counter.value()), Some(1));
    let trim = cache
        .try_trim(32)
        .unwrap_or_else(|error| panic!("cached resized block must trim: {error:?}"));
    assert_eq!(trim.bytes_released(), 48);
    assert_eq!(trim.blocks_released(), 2);
}

#[test]
fn failed_normalized_resize_keeps_the_original_live_class_and_payload() {
    let cache = Cache::<_, 2, 1>::try_new_in(
        ModelAllocator::new(ModelConfig {
            region_bytes: 24,
            max_alignment: 16,
            max_metadata_records: 4,
        })
        .unwrap_or_else(|error| panic!("model fixture creation failed: {error}")),
        classes(),
    )
    .unwrap_or_else(|_| panic!("ordered cache classes must be accepted"));
    let old = request(8, 8);
    let new = request(24, 8);
    let pointer = cache
        .try_allocate(old)
        .unwrap_or_else(|error| panic!("old normalized class must fit: {error}"));
    // SAFETY: The unique old class block covers the initialized byte.
    unsafe { pointer.as_ptr().write(0xC6) };
    // SAFETY: The new normalized class cannot fit, so the old owner must remain untouched.
    assert_eq!(
        unsafe {
            cache.try_resize(
                pointer,
                old,
                new,
                &[ResizeRange {
                    source_offset: 0,
                    destination_offset: 0,
                    len: 1,
                }],
            )
        },
        Err(AllocError::unsupported_layout())
    );
    // SAFETY: The failed resize retains the original pointer and initialized byte.
    assert_eq!(unsafe { pointer.as_ptr().read() }, 0xC6);
    // SAFETY: The old client request still reconstructs its exact 16-byte upstream owner.
    unsafe { cache.release(pointer, old) };
    assert_eq!(cache.cached_blocks(), 1);
}
