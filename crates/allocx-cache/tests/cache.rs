use std::{
    alloc::Layout,
    cell::Cell,
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
    slice::from_raw_parts,
};

use allocx_cache::{Cache, CacheClass};
use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, ExactBase, InPlaceResize, InspectOutput,
    LiveBlock, Release, ResizeRange, Trim,
};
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
        .try_allocate(client_request.exact())
        .unwrap_or_else(|error| panic!("cache miss must allocate upstream: {error}"));
    let before = first.pointer();
    // SAFETY: Dirty the entire private grant before returning it to the cache.
    unsafe {
        before.as_ptr().write_bytes(0xA5, first.granted_len());
        cache.release(first);
    }
    assert_eq!(cache.cached_blocks(), 1);
    assert_eq!(
        cache.upstream().inspect_stats().live_requested_bytes(),
        Some(16)
    );

    let second = cache
        .try_allocate_zeroed(client_request.exact())
        .unwrap_or_else(|error| panic!("cached block must satisfy its class: {error}"));
    assert_eq!(before, second.pointer());
    // SAFETY: Read the zeroed grant from the new receipt, not the retired view.
    unsafe {
        assert_eq!(
            from_raw_parts(second.pointer().as_ptr(), second.granted_len()),
            &[0; 8]
        );
        cache.release(second);
    }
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
    let mut pointer = cache
        .try_allocate(old.exact())
        .unwrap_or_else(|error| panic!("initial class allocation failed: {error}"));
    // SAFETY: The allocation covers eight writable bytes uniquely owned by this test.
    unsafe { pointer.pointer().as_ptr().write_bytes(0x5A, 8) };
    // SAFETY: Cache reconstructs the old 16-byte and new 32-byte upstream requests.
    let ranges = [ResizeRange {
        source_offset: 0,
        destination_offset: 0,
        len: 8,
    }];
    unsafe { cache.try_resize(&mut pointer, new.exact(), &ranges) }
        .unwrap_or_else(|error| panic!("normalized resize failed: {error}"));
    let resized = pointer;
    // SAFETY: The successful resize preserved the initialized prefix of the new live block.
    assert!(
        unsafe { from_raw_parts(resized.pointer().as_ptr(), 8) }
            .iter()
            .all(|byte| *byte == 0x5A)
    );
    // SAFETY: Release uses the new request to reconstruct the normalized 32-byte owner request.
    unsafe { cache.release(resized) };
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
    let mut pointer = cache
        .try_allocate(old.exact())
        .unwrap_or_else(|error| panic!("old normalized class must fit: {error}"));
    // SAFETY: The unique old class block covers the initialized byte.
    unsafe { pointer.pointer().as_ptr().write(0xC6) };
    // SAFETY: The new normalized class cannot fit, so the old owner must remain untouched.
    assert_eq!(
        unsafe {
            cache.try_resize(
                &mut pointer,
                new.exact(),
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
    assert_eq!(unsafe { pointer.pointer().as_ptr().read() }, 0xC6);
    // SAFETY: The old client request still reconstructs its exact 16-byte upstream owner.
    unsafe { cache.release(pointer) };
    assert_eq!(cache.cached_blocks(), 1);
}

struct Probe {
    model: ModelAllocator,
    unwind: Cell<bool>,
}

// SAFETY: Forward unchanged, after verifying that even transformed
// requests never attempt to borrow inaccessible class slop.
unsafe impl Allocate for Probe {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        if goal != goal.request().exact() {
            return Err(AllocError::corrupt_state());
        }
        self.model.try_allocate(goal)
    }
}

// SAFETY: The same live model record is forwarded exactly once.
unsafe impl Release for Probe {
    unsafe fn release(&self, block: LiveBlock) {
        // SAFETY: The caller returned this model's unique block.
        unsafe { self.model.release(block) }
    }
}

// SAFETY: Pre-commit unwind does not change any record or payload;
// the success path preserves the underlying in-place contract.
unsafe impl InPlaceResize for Probe {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        next: AllocGoal,
    ) -> Result<(), AllocError> {
        if next != next.request().exact() {
            return Err(AllocError::corrupt_state());
        }
        if self.unwind.replace(false) {
            inject_failure();
        }
        // SAFETY: Same unique owner and prefix as required by the model.
        unsafe { self.model.try_resize_in_place(current, next) }
    }
}

fn inject_failure() {
    panic!("before inner commit")
}

#[test]
fn exact_cache_rebind_rolls_back_on_refusal_and_unwind_then_changes_class() {
    let probe = Probe {
        model: model(),
        unwind: Cell::new(true),
    };
    let mut cache =
        Cache::<_, 2, 1>::try_new_in(&probe, classes()).unwrap_or_else(|_| panic!("valid table"));
    let small = request(8, 8);
    let large = request(24, 8);
    let mut current = cache
        .try_allocate(small.with_ceiling(64).expect("limit"))
        .expect("miss");
    let before = current.pointer();
    let next = large.with_ceiling(64).expect("limit");
    // SAFETY: The prefix contains a single initialized byte. No access
    // aliases the ticket across the pre-commit unwind, refusal, or renewal.
    unsafe {
        before.add(7).write(19);
        assert!(
            catch_unwind(AssertUnwindSafe(
                || cache.try_resize_in_place(&mut current, next)
            ))
            .is_err()
        );
        assert_eq!(current.request(), small);
        assert_eq!(current.granted_len(), 8);
        let other = cache.try_allocate(small.exact()).expect("adjacent");
        assert_eq!(
            cache.try_resize_in_place(&mut current, next),
            Err(AllocError::exhausted())
        );
        assert_eq!(current.request(), small);
        assert_eq!(current.granted_len(), 8);
        assert_eq!(current.pointer(), before);
        assert_eq!(current.pointer().add(7).read(), 19);
        cache.release(other);
        assert_eq!(
            cache.try_trim(1).expect("clear neighbor").bytes_released(),
            16
        );
        cache
            .try_resize_in_place(&mut current, next)
            .expect("new class");
        assert_eq!(current.request(), large);
        assert_eq!(current.granted_len(), 24);
        assert_eq!(current.pointer(), before);
        assert_eq!(current.pointer().add(7).read(), 19);
        cache.release(current);
        let hit = cache.try_allocate(next).expect("reused");
        assert_eq!(hit.pointer(), before);
        assert_eq!(hit.granted_len(), 24);
        cache.release(hit);
        let bypass = cache
            .try_allocate(request(40, 8).with_ceiling(128).expect("limit"))
            .expect("bypass");
        assert_eq!(bypass.granted_len(), 40);
        cache.release(bypass);
    }
    assert_eq!(probe.model.inspect_stats().live_requested_bytes(), Some(32));
    drop(cache);
    assert_eq!(probe.model.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn cached_slots_stay_one_word_each() {
    assert_eq!(size_of::<Option<ExactBase>>(), size_of::<usize>());
    assert_eq!(
        size_of::<Cache<&ModelAllocator, 2, 8>>() - size_of::<Cache<&ModelAllocator, 2, 0>>(),
        16 * size_of::<usize>()
    );
}
