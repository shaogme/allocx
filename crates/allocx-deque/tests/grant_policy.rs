use core::mem::MaybeUninit;

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::{
    AllocError, ReserveError,
    typed::{GrantPolicy, Growth, ReservePolicy},
};
use allocx_deque::VecDeque;
use allocx_testkit::{GrantFault, GrantRecorder};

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
fn wrapped_head_in_an_odd_grant_survives_refusal_and_is_linearized_on_success() {
    let mut storage = Storage([MaybeUninit::uninit(); 4096]);
    let alloc = storage.endpoint();
    let policy = ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 5 });
    let mut ring = VecDeque::<u8, _>::try_with_capacity_with_policy_in(3, &alloc, policy)
        .expect("initial issuance");
    assert_eq!(ring.requested_capacity(), 3);
    assert_eq!(ring.capacity(), 5);
    for n in 0..5 {
        ring.try_push_back(n).expect("one spare slot");
    }
    for n in 0..4 {
        assert_eq!(ring.pop_front(), Some(n));
    }
    ring.try_push_back(5).expect("one spare slot");
    ring.try_push_back(6).expect("one spare slot");
    let old_head = ring.get(0).expect("live front") as *const u8;
    let old_request = ring.allocation_request();
    ring.try_reserve_with(2, ReservePolicy::EXACT)
        .expect("fits without renewal");
    assert_eq!(ring.get(0).expect("live front") as *const u8, old_head);
    assert_eq!(alloc.resizes(), 0);

    alloc.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
    assert_eq!(
        ring.try_reserve_with(4, ReservePolicy::GROW),
        Err(ReserveError::Alloc(AllocError::quota_exceeded()))
    );
    assert_eq!(ring.get(0).expect("live front") as *const u8, old_head);
    assert_eq!(ring.allocation_request(), old_request);
    assert_eq!(ring.granted_bytes(), 5);
    assert!(ring.iter().copied().eq([4, 5, 6]));
    ring.try_reserve_with(4, ReservePolicy::GROW)
        .expect("successful replacement");
    assert_eq!(ring.requested_bytes(), 7);
    assert!(ring.iter().copied().eq([4, 5, 6]));
    assert!(ring.try_push_front(3).is_ok());
    assert_eq!(ring.pop_back(), Some(6));
    assert!(ring.iter().copied().eq([3, 4, 5]));
    drop(ring);
    assert_eq!(alloc.resizes(), 2);
    assert_eq!(alloc.live(), 0);
    assert_eq!(alloc.mismatches(), 0);
}
