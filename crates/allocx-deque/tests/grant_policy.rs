use core::{
    cell::Cell,
    mem::{ManuallyDrop, MaybeUninit},
};

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::{
    AllocError, InsertErrorKind, Release, ReserveError,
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
    assert_eq!(ring.usable_capacity(), 5);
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
    ring.try_reserve_with(2, ReservePolicy::exact())
        .expect("fits without renewal");
    assert_eq!(ring.get(0).expect("live front") as *const u8, old_head);
    assert_eq!(alloc.resizes(), 0);

    alloc.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
    assert_eq!(
        ring.try_reserve_with(4, ReservePolicy::grow()),
        Err(ReserveError::Alloc(AllocError::quota_exceeded()))
    );
    assert_eq!(ring.get(0).expect("live front") as *const u8, old_head);
    assert_eq!(ring.allocation_request(), old_request);
    assert_eq!(ring.granted_bytes(), 5);
    assert!(ring.iter().copied().eq([4, 5, 6]));
    ring.try_reserve_with(4, ReservePolicy::grow())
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

fn ceiling(bytes: usize) -> ReservePolicy {
    ReservePolicy::new(Growth::Doubling, GrantPolicy::Bounded { max_bytes: bytes })
}

#[test]
fn copy_of_wrapped_live_values_uses_old_authority_and_commits_input_atomically() {
    let mut storage = Storage([MaybeUninit::uninit(); 4096]);
    let alloc = storage.endpoint();
    let initial = ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 127 });
    let mut ring = VecDeque::<[u64; 3], _>::try_with_capacity_with_policy_in(
        3,
        &alloc as &dyn Release,
        initial,
    )
    .expect("valid ring operation");
    assert_eq!((ring.requested_bytes(), ring.granted_bytes()), (72, 127));
    ring.try_extend_from_slice_with(&[[0; 3], [1; 3], [2; 3], [3; 3], [4; 3]], ceiling(0))
        .expect("valid ring operation");
    for n in 0..3 {
        assert_eq!(ring.pop_front(), Some([n; 3]));
        ring.try_push_back_with([n + 5; 3], ceiling(0))
            .expect("valid ring operation");
    }
    let old = ring.get(0).expect("valid ring operation") as *const _;
    let req = ring.allocation_request();
    let bad = ring
        .try_insert_with(6, [42; 3], ceiling(0))
        .expect_err("operation must be refused");
    assert_eq!(
        bad.error(),
        InsertErrorKind::OutOfBounds { index: 6, len: 5 }
    );
    assert_eq!(bad.into_value(), [42; 3]);
    assert_eq!(
        ring.try_extend_from_slice_with(&[[8; 3]], ceiling(140)),
        Err(ReserveError::GrantCeilingTooSmall {
            requested_bytes: 144,
            max_bytes: 140
        })
    );
    assert_eq!(alloc.resizes(), 0);
    alloc.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
    assert_eq!(
        ring.try_extend_from_slice_with(&[[8; 3]], ReservePolicy::grow()),
        Err(ReserveError::Alloc(AllocError::quota_exceeded()))
    );
    assert_eq!(ring.get(0).expect("valid ring operation") as *const _, old);
    assert_eq!(ring.allocation_request(), req);
    assert_eq!(ring.granted_bytes(), 127);
    assert!(ring.iter().copied().eq((3..8).map(|n| [n; 3])));
    assert_eq!(alloc.generation(), 1);
    ring.try_extend_from_slice_with(&[[8; 3]], ReservePolicy::grow())
        .expect("valid ring operation");
    assert_eq!((ring.requested_bytes(), ring.granted_bytes()), (144, 256));
    assert!(ring.iter().copied().eq((3..9).map(|n| [n; 3])));
    assert_ne!(ring.get(0).expect("valid ring operation") as *const _, old);
    ring.try_push_front_with([2; 3], ceiling(0))
        .expect("valid ring operation");
    ring.try_insert_with(0, [1; 3], ceiling(0))
        .expect("valid ring operation");
    let mut rest = [[9; 3], [10; 3], [11; 3], [12; 3]].into_iter();
    let rejected = ring
        .try_extend_with(&mut rest, ceiling(0))
        .expect_err("operation must be refused");
    assert_eq!(rejected.into_value(), [11; 3]);
    assert_eq!(rest.next(), Some([12; 3]));
    assert!(ring.iter().copied().eq((1..11).map(|n| [n; 3])));
    assert_eq!(alloc.generation(), 2);
    drop(ring);
    assert_eq!((alloc.live(), alloc.mismatches()), (0, 0));
}

#[test]
fn zst_copy_checks_logical_overflow_without_allocating_or_replaying() {
    let mut storage = Storage([MaybeUninit::uninit(); 4096]);
    let alloc = storage.endpoint();
    let mut ring = ManuallyDrop::new(VecDeque::new_in(&alloc));
    ring.try_extend_from_slice_with(&[(); usize::MAX], ceiling(0))
        .expect("valid ring operation");
    assert_eq!(ring.len(), usize::MAX);
    assert_eq!(
        (ring.usable_capacity(), ring.spare_capacity()),
        (usize::MAX, 0)
    );
    assert_eq!(ring.requested_bytes(), 0);
    assert_eq!(ring.allocation_request(), None);
    assert_eq!(
        ring.try_extend_from_slice(&[()]),
        Err(ReserveError::CapacityOverflow)
    );
    assert_eq!(
        ring.try_push_front_with((), ceiling(0))
            .expect_err("operation must be refused")
            .error(),
        ReserveError::CapacityOverflow
    );
    assert_eq!(
        ring.try_push_back_with((), ceiling(0))
            .expect_err("operation must be refused")
            .error(),
        ReserveError::CapacityOverflow
    );
    assert_eq!(
        ring.try_insert_with(usize::MAX, (), ceiling(0))
            .expect_err("operation must be refused")
            .error(),
        InsertErrorKind::Reserve(ReserveError::CapacityOverflow)
    );
    ring.try_extend_from_slice_with(&[], ceiling(0))
        .expect("valid ring operation");
    assert_eq!(alloc.generation(), 0);
}

#[repr(align(128))]
struct Owner<'a> {
    id: usize,
    drops: &'a [Cell<usize>; 4],
}

impl Drop for Owner<'_> {
    fn drop(&mut self) {
        let d = &self.drops[self.id];
        d.set(d.get() + 1);
    }
}

#[test]
fn over_aligned_nonclone_front_insert_and_stream_return_exactly_one_owner() {
    let mut storage = Storage([MaybeUninit::uninit(); 4096]);
    let a = storage.endpoint();
    let counts = [const { Cell::new(0) }; 4];
    let mut d = VecDeque::new_in(&a);
    let mut input = (0..4).map(|id| Owner { id, drops: &counts });
    let value = input.next().expect("first value");
    let err = d
        .try_push_front_with(value, ceiling(0))
        .expect_err("ceiling refuses");
    assert!(
        d.try_push_front_with(err.into_value(), ReservePolicy::exact())
            .is_ok()
    );
    assert_eq!(d.allocator().generation(), 1);
    let err = d
        .try_extend_with(&mut input, ceiling(0))
        .expect_err("no spare");
    assert_eq!(input.len(), 2);
    let v = err.into_value();
    assert_eq!(v.id, 1);
    let Err(err) = d.try_insert_with(2, v, ceiling(0)) else {
        panic!("out of bounds accepted");
    };
    assert!(
        d.try_insert_with(0, err.into_value(), ReservePolicy::grow())
            .is_ok()
    );
    assert!(d.try_extend_with(&mut input, ceiling(0)).is_ok());
    assert!(d.iter().map(|x| x.id).eq([1, 0, 2, 3]));
    for x in &d {
        assert!((x as *const Owner<'_>).is_aligned());
    }
    assert!(counts.iter().all(|c| c.get() == 0));
    drop(d.into_iter().next_back());
    assert!(counts.iter().all(|c| c.get() == 1));
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}
