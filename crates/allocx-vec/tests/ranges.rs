use core::{
    cell::Cell,
    iter::FusedIterator,
    mem::forget,
    ops::Range,
    sync::atomic::{AtomicUsize, Ordering},
};
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx_core::{AllocError, ReserveError};
use allocx_testkit::{InspectStatsExt, ModelAllocator, ModelConfig};
use allocx_vec::{
    ExchangeError, ExchangeSide, GrantPolicy, Growth, RangeError, ReservePolicy, Vec,
};

fn model(bytes: usize) -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: bytes,
        max_alignment: 128,
        max_metadata_records: 8,
    })
    .unwrap_or_else(|_| panic!("model configuration"))
}

fn retired(allocator: &ModelAllocator) {
    let stats = allocator.inspect_stats();
    assert_eq!(stats.live_blocks(), Some(0));
    assert_eq!(stats.live_requested_bytes(), Some(0));
}

fn bytes<'a>(allocator: &'a ModelAllocator, input: &[u8]) -> Vec<u8, &'a ModelAllocator> {
    let mut values = Vec::try_with_capacity_in(input.len(), allocator)
        .unwrap_or_else(|_| panic!("fixture capacity"));
    assert_eq!(values.try_extend_from_slice(input), Ok(()));
    values
}

#[test]
fn malformed_ranges_do_not_modify_either_input() {
    let a = model(64);
    let mut v = bytes(&a, &[1, 2, 3]);
    let mut exchange = bytes(&a, &[4]);
    for range in [Range { start: 2, end: 1 }, 0..4, usize::MAX..usize::MAX] {
        assert_eq!(
            v.try_drain(range.clone()).err(),
            Some(RangeError::InvalidBounds)
        );
        assert_eq!(
            v.try_exchange_range(range, &mut exchange),
            Err(ExchangeError::Range(RangeError::InvalidBounds))
        );
    }
    assert_eq!(v.as_slice(), [1, 2, 3]);
    assert_eq!(exchange.as_slice(), [4]);
    drop(v);
    drop(exchange);
    retired(&a);
}

fn fused(_: &impl FusedIterator) {}

#[test]
fn every_small_exchange_and_drain_matches_the_sequence_model() {
    let a = model(64);
    let b = model(64);
    let original = [1, 2, 3, 4, 5];
    let replacements = [6, 7, 8, 9];
    for size in 0..=original.len() {
        let initial = &original[..size];
        for start in 0..=size {
            for end in start..=size {
                let mut v = bytes(&a, initial);
                let base = v.as_ptr();
                let mut drain = v
                    .try_drain(start..end)
                    .unwrap_or_else(|_| panic!("valid range"));
                fused(&drain);
                assert_eq!(drain.size_hint(), (end - start, Some(end - start)));
                let mut expected = initial[start..end].iter().copied();
                assert_eq!(drain.next_back(), expected.next_back());
                assert_eq!(drain.len(), expected.len());
                assert!(drain.by_ref().eq(expected));
                assert_eq!(drain.next_back(), None);
                drop(drain);
                assert_eq!(v.as_ptr(), base);
                assert!(v.iter().eq(initial[..start].iter().chain(&initial[end..])));
                drop(v);
                for count in 0..=replacements.len() {
                    let mut v = bytes(&a, initial);
                    let mut exchange = bytes(&b, &replacements[..count]);
                    let v_base = v.as_ptr();
                    let other_base = exchange.as_ptr();
                    assert_eq!(v.try_exchange_range(start..end, &mut exchange), Ok(()));
                    assert!(
                        v.iter().eq(initial[..start]
                            .iter()
                            .chain(&replacements[..count])
                            .chain(&initial[end..]))
                    );
                    assert_eq!(exchange.as_slice(), &initial[start..end]);
                    if count <= end - start {
                        assert_eq!(v.as_ptr(), v_base);
                    }
                    if count >= end - start {
                        assert_eq!(exchange.as_ptr(), other_base);
                    }
                    drop(v);
                    drop(exchange);
                    retired(&a);
                    retired(&b);
                }
            }
        }
    }
}

#[test]
fn resize_failure_on_either_side_keeps_both_buffers_and_reports_the_failing_side() {
    let a = model(8);
    let b = model(4);
    let mut v = bytes(&a, &[1, 2, 3, 4]);
    let mut exchange = bytes(&b, &[5, 6]);
    let main_base = v.as_ptr();
    let other_base = exchange.as_ptr();
    let exhausted = ReserveError::Alloc(AllocError::exhausted());
    assert_eq!(
        v.try_exchange_range(1..2, &mut exchange),
        Err(ExchangeError::Reserve {
            side: ExchangeSide::Destination,
            cause: exhausted
        })
    );
    assert_eq!(
        v.try_exchange_range(0..3, &mut exchange),
        Err(ExchangeError::Reserve {
            side: ExchangeSide::Exchange,
            cause: exhausted
        })
    );
    assert_eq!(v.as_ptr(), main_base);
    assert_eq!(exchange.as_ptr(), other_base);
    assert_eq!(v.usable_capacity(), 4);
    assert_eq!(exchange.usable_capacity(), 2);
    assert_eq!(v.as_slice(), [1, 2, 3, 4]);
    assert_eq!(exchange.as_slice(), [5, 6]);
    assert_eq!(v.try_exchange_range(1..3, &mut exchange), Ok(()));
    assert_eq!(v.as_slice(), [1, 5, 6, 4]);
    assert_eq!(exchange.as_slice(), [2, 3]);
    drop(v);
    drop(exchange);
    retired(&a);
    retired(&b);
}

#[repr(align(64))]
struct Tracked<'a> {
    id: usize,
    drops: &'a [Cell<usize>],
    fail: Option<usize>,
}

impl Drop for Tracked<'_> {
    fn drop(&mut self) {
        let count = &self.drops[self.id];
        count.set(count.get() + 1);
        assert_ne!(self.fail, Some(self.id), "drop probe");
    }
}

fn tracked<'a>(
    allocator: &'a ModelAllocator,
    drops: &'a [Cell<usize>],
    ids: Range<usize>,
    fail: Option<usize>,
) -> Vec<Tracked<'a>, &'a ModelAllocator> {
    let mut v = Vec::try_with_capacity_in(ids.len(), allocator)
        .unwrap_or_else(|_| panic!("tracked fixture capacity"));
    for id in ids {
        assert!(v.try_push(Tracked { id, drops, fail }).is_ok());
    }
    v
}

#[test]
fn cross_domain_noncopy_values_keep_unique_ownership_through_both_resize_directions() {
    let a = model(2048);
    let b = model(2048);
    let drops = [const { Cell::new(0) }; 9];
    let mut v = tracked(&a, &drops, 0..5, None);
    let mut exchange = tracked(&b, &drops, 5..9, None);
    assert_eq!(v.try_exchange_range(2..3, &mut exchange), Ok(()));
    assert!(v.iter().map(|t| t.id).eq([0, 1, 5, 6, 7, 8, 3, 4]));
    assert!(exchange.iter().map(|t| t.id).eq([2]));
    assert_eq!(v.try_exchange_range(1..7, &mut exchange), Ok(()));
    assert!(v.iter().map(|t| t.id).eq([0, 2, 4]));
    assert!(exchange.iter().map(|t| t.id).eq([1, 5, 6, 7, 8, 3]));
    assert!(drops.iter().all(|count| count.get() == 0));
    drop(v);
    drop(exchange);
    assert!(drops.iter().all(|count| count.get() == 1));
    retired(&a);
    retired(&b);
}

#[test]
fn forgotten_drain_leaks_only_unconsumed_items_and_the_parent_can_reuse_their_slots() {
    let a = model(2048);
    let drops = [const { Cell::new(0) }; 8];
    let mut v = tracked(&a, &drops, 0..7, None);
    let mut drain = v.try_drain(1..5).unwrap_or_else(|_| panic!("valid drain"));
    assert_eq!(drain.next().map(|t| t.id), Some(1));
    assert_eq!(drain.next_back().map(|t| t.id), Some(4));
    forget(drain);
    assert!(v.iter().map(|t| t.id).eq([0, 5, 6]));
    assert!(
        v.try_push(Tracked {
            id: 7,
            drops: &drops,
            fail: None
        })
        .is_ok()
    );
    drop(v);
    assert_eq!(drops.map(Cell::into_inner), [1, 1, 0, 0, 1, 1, 1, 1]);
    retired(&a);
}

#[test]
fn drain_retires_before_panicking_drop_and_does_not_retry_or_release_parent() {
    let a = model(2048);
    let drops = [const { Cell::new(0) }; 6];
    let mut v = tracked(&a, &drops, 0..6, Some(2));
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        drop(v.try_drain(1..4).unwrap_or_else(|_| panic!("valid drain")));
    }));
    assert!(outcome.is_err());
    assert!(v.iter().map(|t| t.id).eq([0, 4, 5]));
    assert_eq!(a.inspect_stats().live_blocks(), Some(1));
    drop(v);
    assert_eq!(drops.map(Cell::into_inner), [1, 1, 1, 0, 1, 1]);
    retired(&a);
}

#[cfg(feature = "panic-api")]
#[test]
fn panicking_drain_checks_bounds_before_moving() {
    let a = model(64);
    let mut v = bytes(&a, &[1, 2]);
    assert!(catch_unwind(AssertUnwindSafe(|| drop(v.drain(1..3)))).is_err());
    assert_eq!(v.drain(0..1).next(), Some(1));
    assert_eq!(v.as_slice(), [2]);
}

static ZST_DROPS: AtomicUsize = AtomicUsize::new(0);

#[repr(align(128))]
struct AlignedZst;

impl Drop for AlignedZst {
    fn drop(&mut self) {
        ZST_DROPS.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn aligned_zero_sized_exchange_and_drain_transfer_logical_values_without_allocating() {
    let a = model(64);
    let mut v = Vec::new_in(&a);
    let mut exchange = Vec::new_in(&a);
    for _ in 0..4 {
        assert!(v.try_push(AlignedZst).is_ok());
    }
    assert!(exchange.try_push(AlignedZst).is_ok());
    assert_eq!(v.try_exchange_range(1..4, &mut exchange), Ok(()));
    assert_eq!(exchange.len(), 3);
    assert_eq!(v.len(), 2);
    let mut drain = exchange
        .try_drain(0..3)
        .unwrap_or_else(|_| panic!("valid drain"));
    drop(drain.next_back());
    drop(drain);
    drop(v);
    drop(exchange);
    assert_eq!(ZST_DROPS.load(Ordering::Relaxed), 5);
    assert_eq!(a.inspect_stats().peak_live_bytes(), Some(0));
}

#[test]
fn capacity_overflow_checks_even_logical_zst_lengths() {
    let a = model(64);
    let mut v = Vec::new_in(&a);
    let mut exchange = Vec::new_in(&a);
    assert!(v.try_push(()).is_ok());
    assert_eq!(exchange.try_extend_from_slice(&[(); usize::MAX]), Ok(()));
    let splice = v.try_exchange_range(1..1, &mut exchange);
    let reserve = exchange.try_reserve_with(
        1,
        ReservePolicy::new(Growth::ThreeHalves, GrantPolicy::Exact),
    );
    let len = exchange.len();
    forget(exchange);
    assert_eq!(
        splice,
        Err(ExchangeError::Reserve {
            side: ExchangeSide::Destination,
            cause: ReserveError::CapacityOverflow
        })
    );
    assert_eq!(reserve, Err(ReserveError::CapacityOverflow));
    assert_eq!(v.len(), 1);
    assert_eq!(len, usize::MAX);
    retired(&a);
}

#[test]
fn growth_is_per_request_and_a_failed_preference_is_not_retried() {
    let a = model(13);
    let mut v = bytes(&a, &[0; 5]);
    assert_eq!(
        v.try_reserve_with(1, ReservePolicy::grow()),
        Err(ReserveError::Alloc(AllocError::exhausted()))
    );
    assert_eq!(v.usable_capacity(), 5);
    assert_eq!(
        v.try_reserve_with(
            1,
            ReservePolicy::new(Growth::ThreeHalves, GrantPolicy::Exact)
        ),
        Ok(())
    );
    assert_eq!(v.usable_capacity(), 8);
    assert_eq!(v.try_reserve_with(1, ReservePolicy::exact()), Ok(()));
    assert_eq!(v.usable_capacity(), 8);
    assert_eq!(
        v.try_reserve_with(usize::MAX, ReservePolicy::exact()),
        Err(ReserveError::CapacityOverflow)
    );
    drop(v);
    retired(&a);

    let b = model(512);
    let mut other = Vec::<u16, _>::new_in(&b);
    assert_eq!(
        other.try_reserve_with(
            1,
            ReservePolicy::new(Growth::ThreeHalves, GrantPolicy::Exact)
        ),
        Ok(())
    );
    assert_eq!(other.usable_capacity(), 4);
    assert_eq!(other.try_reserve_with(5, ReservePolicy::exact()), Ok(()));
    assert_eq!(other.usable_capacity(), 5);
    assert_eq!(
        other.try_reserve_with(
            6,
            ReservePolicy::new(Growth::ThreeHalves, GrantPolicy::Exact)
        ),
        Ok(())
    );
    assert_eq!(other.usable_capacity(), 8);
    assert_eq!(other.try_reserve(9), Ok(()));
    assert_eq!(other.usable_capacity(), 16);
    assert_eq!(
        other.try_reserve_with(
            33,
            ReservePolicy::new(Growth::ThreeHalves, GrantPolicy::Exact)
        ),
        Ok(())
    );
    assert_eq!(other.usable_capacity(), 33);
    assert_eq!(
        other.try_reserve_with(
            isize::MAX as usize,
            ReservePolicy::new(Growth::ThreeHalves, GrantPolicy::Exact)
        ),
        Err(ReserveError::CapacityOverflow)
    );
    drop(other);
    retired(&b);
}
