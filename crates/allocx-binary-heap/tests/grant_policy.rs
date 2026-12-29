use core::mem::MaybeUninit;

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::{
    AllocError, Release, ReserveError, TryReserve,
    typed::{GrantPolicy, Growth, ReservePolicy},
};
use allocx_testkit::{GrantFault, GrantRecorder};

use allocx_binary_heap::{BatchError, BinaryHeap};
use allocx_vec::{ExchangeError, ExchangeSide, Vec};

#[repr(align(4096))]
struct Storage([MaybeUninit<u8>; 4096]);

impl Storage {
    fn endpoint(&mut self) -> GrantRecorder<Buddy<BufferSource<'_>, Inline64K>> {
        let options = BuddyOptions {
            root_order: 12,
            min_order: 4,
        };
        let geometry = Geometry::try_new(options, 1).expect("valid geometry");
        GrantRecorder::new(
            Buddy::try_new_in(BufferSource::new(&mut self.0), geometry, Inline64K::new())
                .expect("one root"),
        )
    }
}

#[test]
fn heapify_and_sorted_conversion_keep_the_original_grant() {
    let mut storage = Storage([MaybeUninit::uninit(); 4096]);
    let alloc = storage.endpoint();
    let policy = ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 13 });
    let mut values =
        Vec::try_with_capacity_with_policy_in(2, &alloc, policy).expect("initial issuance");
    values
        .try_extend_from_slice(&[3u32, 1, 2])
        .expect("authorized slots");
    let pointer = values.as_ptr();
    let request = values.allocation_request();
    let heap = BinaryHeap::from_vec(values);
    assert_eq!(heap.peek(), Some(&3));
    assert_eq!(heap.allocation_request(), request);
    assert_eq!(heap.requested_bytes(), 8);
    assert_eq!(heap.granted_bytes(), 13);
    let sorted = heap.into_sorted_vec();
    assert_eq!(sorted.as_slice(), [1, 2, 3]);
    assert_eq!(sorted.as_ptr(), pointer);
    assert_eq!(sorted.allocation_request(), request);
    drop(sorted);
    assert_eq!(alloc.live(), 0);
    assert_eq!(alloc.mismatches(), 0);
}

fn bounded(bytes: usize) -> ReservePolicy {
    ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: bytes })
}

#[test]
fn two_issuers_keep_their_tickets_through_batch_refusal_retry_and_sort() {
    let mut store = Storage([MaybeUninit::uninit(); 4096]);
    let mut other = Storage([MaybeUninit::uninit(); 4096]);
    let a = store.endpoint();
    let b = other.endpoint();
    let mut h = BinaryHeap::new_in(&a as &dyn Release);
    h.try_extend_with(&mut [2u32, 7].into_iter(), ReservePolicy::exact())
        .expect("valid heap fixture");
    assert_eq!((h.requested_bytes(), h.granted_bytes()), (8, 8));
    let mut batch = Vec::try_with_capacity_with_policy_in(3, &b as &dyn Release, bounded(15))
        .expect("valid heap fixture");
    assert_eq!(
        h.try_append_batch_with(&mut batch, &mut [], bounded(0)),
        Ok(())
    );
    batch
        .try_extend_from_slice(&[3, 9, 1])
        .expect("valid heap fixture");
    let old_h = h.iter().as_slice().as_ptr();
    let old_b = batch.as_ptr();
    let h_ticket = h.allocation_request();
    let b_ticket = batch.allocation_request();
    let generation = (a.generation(), b.generation());
    let mut scratch = [0; 5];
    assert_eq!(
        h.try_append_batch_with(&mut batch, &mut scratch[..4], bounded(0)),
        Err(BatchError::ScratchTooSmall { required: 5 })
    );
    assert_eq!(
        h.try_append_batch_with(&mut batch, &mut scratch, bounded(19)),
        Err(BatchError::Exchange(ExchangeError::Reserve {
            side: ExchangeSide::Destination,
            cause: ReserveError::GrantCeilingTooSmall {
                requested_bytes: 20,
                max_bytes: 19
            }
        }))
    );
    a.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
    assert_eq!(
        h.try_append_batch_with(&mut batch, &mut scratch, ReservePolicy::grow()),
        Err(BatchError::Exchange(ExchangeError::Reserve {
            side: ExchangeSide::Destination,
            cause: ReserveError::Alloc(AllocError::quota_exceeded())
        }))
    );
    assert_eq!(h.iter().as_slice(), [7, 2]);
    assert_eq!(h.iter().as_slice().as_ptr(), old_h);
    assert_eq!(h.allocation_request(), h_ticket);
    assert_eq!(batch.as_slice(), [3, 9, 1]);
    assert_eq!(batch.as_ptr(), old_b);
    assert_eq!(batch.allocation_request(), b_ticket);
    assert_eq!((a.generation(), b.generation()), generation);
    h.try_append_batch_with(&mut batch, &mut scratch, ReservePolicy::grow())
        .expect("valid heap fixture");
    assert_eq!((h.requested_bytes(), h.granted_bytes()), (20, 32));
    assert_eq!(batch.len(), 0);
    assert_eq!(batch.as_ptr(), old_b);
    assert_eq!(batch.allocation_request(), b_ticket);
    assert_eq!(batch.granted_bytes(), 15);
    let mut tail = [6, 0, 5, 8, 4].into_iter();
    assert_eq!(
        h.try_extend_with(&mut tail, bounded(0))
            .expect_err("operation must be refused")
            .into_value(),
        8
    );
    assert_eq!(tail.as_slice(), [4]);
    assert_eq!(a.generation(), generation.0 + 1);
    assert_eq!(b.generation(), generation.1);
    let sorted = h.into_sorted_vec();
    assert_eq!(sorted.as_slice(), [0, 1, 2, 3, 5, 6, 7, 9]);
    drop((batch, sorted));
    assert_eq!((a.live(), b.live()), (0, 0));
    assert_eq!((a.mismatches(), b.mismatches()), (0, 0));
}

#[test]
fn reserving_unsortable_nonclone_values_uses_no_comparison_and_no_hidden_policy() {
    struct Unordered(u32);
    let mut store = Storage([MaybeUninit::uninit(); 4096]);
    let a = store.endpoint();
    let mut h = BinaryHeap::<Unordered, _>::new_in(&a as &dyn Release);
    h.try_reserve_with(1, ReservePolicy::known())
        .expect("valid heap fixture");
    assert_eq!(h.spare_capacity(), 4);
    TryReserve::try_reserve(&mut h, 4).expect("valid heap fixture");
    h.try_reserve(5).expect("valid heap fixture");
    assert_eq!((h.requested_bytes(), h.granted_bytes()), (20, 20));
    assert_eq!(h.iter().map(|v| v.0).sum::<u32>(), 0);
}
