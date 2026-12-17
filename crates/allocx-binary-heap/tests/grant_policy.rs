use core::mem::MaybeUninit;

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::typed::{GrantPolicy, Growth, ReservePolicy};
use allocx_testkit::GrantRecorder;

use allocx_binary_heap::BinaryHeap;
use allocx_vec::Vec;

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
