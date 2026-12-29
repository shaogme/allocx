use core::{
    alloc::Layout,
    cell::Cell,
    cmp::Ordering,
    mem::{MaybeUninit, forget},
};
use std::{
    collections::BinaryHeap as StdHeap,
    panic::{AssertUnwindSafe, catch_unwind},
    vec::Vec as StdVec,
};

use allocx_arena::{Arena, Bump};
use allocx_binary_heap::{BatchError, BinaryHeap};
use allocx_buffer::BufferSource;
use allocx_core::{
    AllocError, AllocRequest, Release, ReserveError,
    typed::{GrantPolicy, Growth, ReservePolicy},
};
use allocx_vec::{ExchangeError, ExchangeSide, Vec};

fn arena(storage: &mut [MaybeUninit<u8>]) -> Arena<BufferSource<'_>> {
    let layout =
        Layout::from_size_align(storage.len(), 1).unwrap_or_else(|_| panic!("fixture layout"));
    let request = AllocRequest::try_new(layout).unwrap_or_else(|_| panic!("fixture request"));
    Arena::try_new_in(BufferSource::new(storage), request, Bump)
        .unwrap_or_else(|_| panic!("fixture arena"))
}

fn values<A: Release>(allocator: A, input: &[i32]) -> Vec<i32, A> {
    let mut v = Vec::try_with_capacity_in(input.len(), allocator)
        .unwrap_or_else(|_| panic!("fixture capacity"));
    assert_eq!(v.try_extend_from_slice(input), Ok(()));
    v
}

fn compare_with_std(initial: &[i32], incoming: &[i32]) {
    let mut primary = [MaybeUninit::uninit(); 4096];
    let mut secondary = [MaybeUninit::uninit(); 4096];
    let mut a = arena(&mut primary);
    let mut b = arena(&mut secondary);
    let input = values(&a, initial);
    let base = input.as_ptr();
    let used = a.used();
    let mut heap = BinaryHeap::from_vec(input);
    assert_eq!(a.used(), used);
    assert_eq!(heap.iter().as_slice().as_ptr(), base);
    assert_eq!(heap.usable_capacity(), initial.len());
    let mut batch = values(&b as &dyn Release, incoming);
    let batch_base = batch.as_ptr();
    let mut scratch = [usize::MAX; 130];
    let len = initial.len() + incoming.len();
    assert_eq!(heap.try_append_batch(&mut batch, &mut scratch), Ok(()));
    assert_eq!(scratch[len], usize::MAX);
    assert_eq!(batch.as_ptr(), batch_base);
    assert_eq!(batch.usable_capacity(), incoming.len());
    assert!(batch.is_empty());
    let mut reference = initial
        .iter()
        .chain(incoming)
        .copied()
        .collect::<StdHeap<_>>();
    while let Some(expected) = reference.pop() {
        assert_eq!(heap.pop(), Some(expected));
    }
    assert_eq!(heap.pop(), None);
    drop(batch);
    drop(heap);
    assert_eq!(a.try_reset(), Ok(()));
    assert_eq!(b.try_reset(), Ok(()));
}

#[test]
fn floyd_and_batch_match_standard_heap_across_shapes_and_orders() {
    let mut input = [0; 129];
    let mut state = 0xabcd_1234_u32;
    for shape in 0..4 {
        for (i, item) in input.iter_mut().enumerate() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *item = match shape {
                0 => 7,
                1 => i as i32,
                2 => -(i as i32),
                _ => (state % 53) as i32,
            };
        }
        for (n, m) in [
            (0, 0),
            (0, 1),
            (1, 0),
            (1, 128),
            (128, 1),
            (64, 65),
            (0, 129),
            (129, 0),
        ] {
            compare_with_std(&input[..n], &input[n..n + m]);
        }
    }
}

#[test]
fn empty_scratch_and_failed_resize_leave_the_heap_and_batch_intact() {
    let mut primary = [MaybeUninit::uninit(); 32];
    let mut secondary = [MaybeUninit::uninit(); 128];
    let mut a = arena(&mut primary);
    let mut b = arena(&mut secondary);
    let mut heap = BinaryHeap::from_vec(values(&a, &[7, 4, 5, 3]));
    let mut batch = values(&b, &[]);
    assert_eq!(heap.try_append_batch(&mut batch, &mut []), Ok(()));
    assert_eq!(batch.try_extend_from_slice(&[10, 2, 6]), Ok(()));
    let heap_base = heap.iter().as_slice().as_ptr();
    let batch_base = batch.as_ptr();
    let mut scratch = [usize::MAX; 7];
    assert_eq!(
        heap.try_append_batch(&mut batch, &mut scratch[..6]),
        Err(BatchError::ScratchTooSmall { required: 7 })
    );
    assert_eq!(
        heap.try_append_batch(&mut batch, &mut scratch),
        Err(BatchError::Exchange(ExchangeError::Reserve {
            side: ExchangeSide::Destination,
            cause: ReserveError::Alloc(AllocError::exhausted())
        }))
    );
    assert_eq!(heap.iter().as_slice(), [7, 4, 5, 3]);
    assert_eq!(batch.as_slice(), [10, 2, 6]);
    assert_eq!(heap.iter().as_slice().as_ptr(), heap_base);
    assert_eq!(batch.as_ptr(), batch_base);
    assert_eq!(heap.usable_capacity(), 4);
    assert_eq!(batch.usable_capacity(), 4);
    drop(heap);
    drop(batch);
    assert_eq!(a.try_reset(), Ok(()));
    assert_eq!(b.try_reset(), Ok(()));
}

#[test]
fn combined_zst_length_overflow_precedes_scratch_or_comparison() {
    let mut storage = [MaybeUninit::uninit(); 32];
    let a = arena(&mut storage);
    let mut heap = BinaryHeap::new_in(&a);
    assert!(heap.try_push(()).is_ok());
    let mut batch = Vec::new_in(&a);
    assert_eq!(batch.try_extend_from_slice(&[(); usize::MAX]), Ok(()));
    let outcome = heap.try_append_batch_with(&mut batch, &mut [], ReservePolicy::known());
    let batch_len = batch.len();
    forget(batch);
    assert_eq!(outcome, Err(BatchError::CapacityOverflow));
    assert_eq!(batch_len, usize::MAX);
    assert_eq!(heap.len(), 1);
    assert_eq!(a.live_blocks(), 0);
}

#[derive(Default)]
struct Audit {
    comparisons: Cell<usize>,
    fail: Cell<Option<usize>>,
    inconsistent: bool,
    drops: [Cell<usize>; 10],
}

struct Probe<'a> {
    id: usize,
    audit: &'a Audit,
}

impl Drop for Probe<'_> {
    fn drop(&mut self) {
        let slot = &self.audit.drops[self.id];
        slot.set(slot.get() + 1);
    }
}

impl PartialEq for Probe<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for Probe<'_> {}

impl PartialOrd for Probe<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Probe<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        let call = self.audit.comparisons.get();
        self.audit.comparisons.set(call + 1);
        assert_ne!(self.audit.fail.get(), Some(call), "comparison probe");
        if self.audit.inconsistent {
            return Ordering::Less;
        }
        self.id.cmp(&other.id)
    }
}

fn probes<'a, A: Release>(allocator: A, audit: &'a Audit, ids: &[usize]) -> Vec<Probe<'a>, A> {
    let mut input = Vec::try_with_capacity_in(ids.len(), allocator)
        .unwrap_or_else(|_| panic!("probe capacity"));
    for &id in ids {
        assert!(input.try_push(Probe { id, audit }).is_ok());
    }
    input
}

#[test]
fn every_floyd_comparison_can_unwind_without_losing_an_owner() {
    let mut storage = [MaybeUninit::uninit(); 4096];
    let mut a = arena(&mut storage);
    for fail in 0..=20 {
        let audit = Audit::default();
        let input = probes(&a, &audit, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        audit.fail.set(Some(fail));
        let attempt = catch_unwind(AssertUnwindSafe(|| BinaryHeap::from_vec(input)));
        let done = attempt.is_ok();
        drop(attempt);
        assert!(audit.drops.iter().all(|count| count.get() == 1));
        assert_eq!(a.try_reset(), Ok(()));
        if done {
            assert_eq!(audit.comparisons.get(), fail);
            return;
        }
    }
    panic!("Floyd should require fewer than twice the input length in comparisons");
}

#[test]
fn every_batch_comparison_precedes_reservation_and_any_move() {
    let mut storage = [MaybeUninit::uninit(); 4096];
    let mut a = arena(&mut storage);
    let audit = Audit::default();
    let mut heap = BinaryHeap::from_vec(probes(&a, &audit, &[5, 3, 2, 0]));
    let mut batch = probes(&a, &audit, &[1, 8, 4, 7, 9, 6]);
    let used = a.used();
    let mut order = [usize::MAX; 10];
    audit.comparisons.set(0);
    assert_eq!(
        heap.try_append_batch(&mut batch, &mut order[..9]),
        Err(BatchError::ScratchTooSmall { required: 10 })
    );
    assert_eq!(audit.comparisons.get(), 0);
    for fail in 0..=20 {
        audit.comparisons.set(0);
        audit.fail.set(Some(fail));
        let attempt = catch_unwind(AssertUnwindSafe(|| {
            heap.try_append_batch_with(&mut batch, &mut order, ReservePolicy::known())
        }));
        if let Ok(outcome) = attempt {
            assert_eq!(outcome, Ok(()));
            assert_eq!(audit.comparisons.get(), fail);
            break;
        }
        assert_eq!(audit.comparisons.get(), fail + 1);
        assert_eq!(a.used(), used);
        assert_eq!(heap.usable_capacity(), 4);
        assert_eq!(batch.usable_capacity(), 6);
        assert!(heap.iter().map(|v| v.id).eq([5, 3, 2, 0]));
        assert!(batch.iter().map(|v| v.id).eq([1, 8, 4, 7, 9, 6]));
        assert!(audit.drops.iter().all(|count| count.get() == 0));
    }
    assert!(batch.is_empty());
    audit.fail.set(None);
    assert!(heap.into_sorted_vec().iter().map(|v| v.id).eq(0..10));
    drop(batch);
    assert!(audit.drops.iter().all(|count| count.get() == 1));
    assert_eq!(a.try_reset(), Ok(()));
}

#[test]
fn invalid_order_cannot_break_the_permutation_or_lose_values() {
    let mut storage = [MaybeUninit::uninit(); 4096];
    let mut a = arena(&mut storage);
    let audit = Audit {
        inconsistent: true,
        ..Audit::default()
    };
    let mut heap = BinaryHeap::from_vec(probes(&a, &audit, &[1, 5, 7, 9]));
    let mut batch = probes(&a, &audit, &[8, 6, 4, 3, 2, 0]);
    assert_eq!(
        heap.try_append_batch(&mut batch, &mut [usize::MAX; 10]),
        Ok(())
    );
    let mut actual = heap.into_iter().map(|v| v.id).collect::<StdVec<_>>();
    actual.sort_unstable();
    assert!(actual.into_iter().eq(0..10));
    drop(batch);
    assert!(audit.drops.iter().all(|count| count.get() == 1));
    assert_eq!(a.try_reset(), Ok(()));
}

#[test]
fn single_refusal_does_not_compare_but_reservation_survives_each_comparison_unwind() {
    let mut pool = [MaybeUninit::uninit(); 4096];
    let mut a = arena(&mut pool);
    for fail in 0..=2 {
        let audit = Audit::default();
        let mut heap = BinaryHeap::from_vec(probes(&a, &audit, &[5, 3, 2, 0]));
        audit.comparisons.set(0);
        let rejected = heap
            .try_push_with(
                Probe {
                    id: 9,
                    audit: &audit,
                },
                ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 0 }),
            )
            .expect_err("preflight must refuse");
        let value = rejected.into_value();
        assert_eq!(value.id, 9);
        assert_eq!(audit.comparisons.get(), 0);
        assert_eq!(heap.usable_capacity(), 4);
        audit.fail.set(Some(fail));
        let result = catch_unwind(AssertUnwindSafe(|| {
            heap.try_push_with(value, ReservePolicy::exact())
        }));
        assert_eq!(heap.usable_capacity(), 5);
        if fail < 2 {
            assert!(result.is_err());
            assert!(heap.iter().map(|v| v.id).eq([5, 3, 2, 0]));
            assert_eq!(audit.drops[9].get(), 1);
        } else {
            assert!(result.expect("expected comparison outcome").is_ok());
            assert_eq!(heap.peek().expect("expected comparison outcome").id, 9);
        }
        drop(heap);
        for id in [5, 3, 2, 0, 9] {
            assert_eq!(audit.drops[id].get(), 1);
        }
        assert_eq!(a.try_reset(), Ok(()));
    }
}
