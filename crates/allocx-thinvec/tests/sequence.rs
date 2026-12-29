use std::{
    cell::Cell,
    mem::{align_of, size_of},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    rc::Rc,
};

use allocx_bench::HostSystem;
use allocx_core::{
    AllocError, AllocGoal, Allocate, AllocatorAware, LiveBlock, NewIn, Release, TryCloneIn,
    TryExtend, TryFromIterIn, TryPush, TryReserve, TryWithCapacityIn,
};
use allocx_testkit::{GrantFault, GrantRecorder};
use allocx_thinvec::{GrantPolicy, Growth, ReserveError, ReservePolicy, ThinVec};

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[repr(align(128))]
struct Wide(u64);

#[test]
fn layout_and_empty_states() {
    const WORD: usize = size_of::<usize>();
    assert_eq!(size_of::<ThinVec<Wide, HostSystem>>(), WORD);
    assert_eq!(size_of::<ThinVec<u64, &HostSystem>>(), 2 * WORD);
    assert_eq!(size_of::<ThinVec<u64, &dyn Release>>(), 3 * WORD);
    assert_eq!(align_of::<ThinVec<Wide, HostSystem>>(), align_of::<usize>());
    let rec = GrantRecorder::<_, 1>::new(HostSystem);
    let mut wide = ThinVec::<Wide, _>::new_in(&rec);
    assert_eq!(wide.as_slice().as_ptr().addr() % 128, 0);
    assert_eq!(
        [
            wide.requested_bytes(),
            wide.granted_bytes(),
            rec.generation()
        ],
        [0, 0, 0]
    );
    wide.try_push(Wide(10)).expect("wide");
    wide.try_reserve(31).expect("move");
    assert_eq!(wide.as_slice().as_ptr().addr() % 128, 0);
    assert_eq!(wide[0], Wide(10));
    wide.clear();
    assert!(wide.requested_bytes() > 0);
    wide.try_shrink_request().expect("retire");
    assert_eq!(wide.allocation_request(), None);
    assert_eq!((rec.live(), rec.mismatches()), (0, 0));
}

#[test]
fn slice_and_iterator_match_a_reference_trace() {
    let mut x = 51u64;
    let mut target = ThinVec::new_in(HostSystem);
    let mut expected = Vec::new();
    for _ in 0..if cfg!(miri) { 100 } else { 4000 } {
        x = x.wrapping_mul(2862933555777941757).wrapping_add(3037000493);
        match x % 11 {
            0 => {
                assert_eq!(target.pop(), expected.pop());
            }
            1 => {
                let n = x as usize % 32;
                target.truncate(n);
                expected.truncate(n);
            }
            2 => {
                target.try_shrink_exact().expect("exact");
            }
            3 if !expected.is_empty() => {
                target.as_mut_slice()[0] = x;
                expected[0] = x;
            }
            4 => {
                target
                    .try_reserve_with(5, ReservePolicy::known())
                    .expect("reserve");
            }
            _ => {
                target.try_push(x).expect("push");
                expected.push(x);
            }
        }
        assert_eq!(target.as_slice(), expected);
        assert!(target.usable_capacity() >= target.len());
    }
    assert_eq!((&mut target).into_iter().count(), expected.len());
    assert_eq!(
        target.try_clone_in(HostSystem).expect("clone").as_slice(),
        expected
    );
    let mut lhs = target.into_iter();
    let mut rhs = expected.into_iter();
    while rhs.len() != 0 {
        assert_eq!(lhs.len(), rhs.len());
        assert_eq!(lhs.next(), rhs.next());
        assert_eq!(lhs.next_back(), rhs.next_back());
    }
    assert_eq!(lhs.next(), None);
}

#[derive(Debug)]
struct Mark<'a> {
    id: usize,
    seen: &'a [Cell<u32>],
    fault: &'a Cell<Option<usize>>,
}

impl Drop for Mark<'_> {
    fn drop(&mut self) {
        self.seen[self.id].set(self.seen[self.id].get() + 1);
        if self.fault.get() == Some(self.id) {
            self.fault.set(None);
            panic!("once");
        }
    }
}

#[test]
fn panic_drop_and_consumer_leave_no_duplicate_or_ticket() {
    for mode in [0, 1, 2] {
        let seen = [const { Cell::new(0) }; 5];
        let fault = Cell::new(None);
        let rec = GrantRecorder::<_, 1>::new(HostSystem);
        let mut v = ThinVec::new_in(&rec);
        for i in 0..5 {
            v.try_push(Mark {
                id: i,
                seen: &seen,
                fault: &fault,
            })
            .expect("push");
        }
        fault.set(Some(2));
        match mode {
            0 => {
                assert!(catch_unwind(AssertUnwindSafe(|| drop(v))).is_err());
            }
            1 => {
                let mut i = v.into_iter();
                drop(i.next());
                drop(i.next_back());
                assert!(catch_unwind(AssertUnwindSafe(|| drop(i))).is_err());
            }
            _ => {
                assert!(catch_unwind(AssertUnwindSafe(|| v.truncate(2))).is_err());
                assert_eq!(v.len(), 2);
                drop(v);
            }
        }
        assert!(seen.iter().all(|s| s.get() == 1));
        assert_eq!((rec.live(), rec.mismatches()), (0, 0));
    }
}

#[test]
fn clone_panic_keeps_source_and_releases_partial_destination() {
    #[derive(Debug)]
    struct Item<'a>(&'a Cell<usize>, usize);
    impl Clone for Item<'_> {
        fn clone(&self) -> Self {
            assert_ne!(self.1, 2);
            Self(self.0, self.1)
        }
    }
    impl Drop for Item<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }
    let calls = Cell::new(0);
    let mut v = ThinVec::new_in(HostSystem);
    for i in 0..4 {
        v.try_push(Item(&calls, i)).expect("source");
    }
    let dest = GrantRecorder::<_, 1>::new(HostSystem);
    assert!(catch_unwind(AssertUnwindSafe(|| v.try_clone_in(&dest))).is_err());
    assert_eq!(calls.get(), 2);
    assert_eq!(v.len(), 4);
    assert_eq!(dest.live(), 0);
    drop(v);
    assert_eq!(calls.get(), 6);
}

thread_local! {static DROPS: Cell<usize> = const {Cell::new(0)};}
#[derive(Debug)]
#[repr(align(256))]
struct AlignedZ;

impl Drop for AlignedZ {
    fn drop(&mut self) {
        DROPS.with(|n| n.set(n.get() + 1));
    }
}

#[test]
fn zst_count_carries_destructor_ownership_without_an_allocation() {
    DROPS.with(|n| n.set(0));
    let rec = GrantRecorder::<_, 1>::new(HostSystem);
    let mut v = ThinVec::<AlignedZ, _>::try_with_capacity_in(usize::MAX, &rec).expect("logical");
    assert_eq!(v.as_slice().as_ptr().addr() % 256, 0);
    assert_eq!(v.usable_capacity(), usize::MAX);
    for _ in 0..4 {
        v.try_push(AlignedZ).expect("zst");
    }
    assert_eq!(
        v.try_reserve(usize::MAX),
        Err(ReserveError::CapacityOverflow)
    );
    v.try_shrink_exact().expect("no block");
    drop(v.pop());
    let mut i = v.into_iter();
    drop(i.next_back());
    drop(i);
    assert_eq!(rec.generation(), 0);
    assert_eq!(rec.live(), 0);
    DROPS.with(|n| assert_eq!(n.get(), 4));
}

#[test]
fn checked_capacity_and_recoverable_traits_preserve_all_inputs() {
    let alloc = GrantRecorder::<_, 1>::new(HostSystem);
    let mut v = <ThinVec<u64, _> as NewIn>::new_in(&alloc);
    assert!(ptr::eq(*AllocatorAware::allocator(&v), &alloc));
    assert_eq!(
        TryReserve::try_reserve(&mut v, usize::MAX),
        Err(ReserveError::CapacityOverflow)
    );
    let p = ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 1 });
    assert!(matches!(
        v.try_reserve_with(1, p),
        Err(ReserveError::GrantCeilingTooSmall { .. })
    ));
    assert_eq!(alloc.generation(), 0);
    let mut i = [1, 2, 3].into_iter();
    alloc.inject(GrantFault::Refuse(AllocError::exhausted()));
    assert_eq!(
        TryExtend::try_extend(&mut v, &mut i)
            .expect_err("refusal")
            .into_value(),
        1
    );
    assert_eq!(i.next(), Some(2));
    TryPush::try_push(&mut v, 42).expect("ok");
    let c = TryCloneIn::try_clone_in(&v, HostSystem).expect("clone");
    assert_eq!(c.as_slice(), [42]);
    alloc.inject(GrantFault::Refuse(AllocError::exhausted()));
    let parts = ThinVec::<u64, _>::try_from_iter_in([5, 6], &alloc)
        .err()
        .expect("early refusal")
        .into_parts();
    assert!(parts.partial.is_empty());
    assert_eq!(parts.failed, None);
    assert_eq!(parts.remaining.collect::<Vec<_>>(), [5, 6]);
    let made = <ThinVec<u64, _> as TryWithCapacityIn>::try_with_capacity_in(3, HostSystem)
        .expect("capacity");
    assert_eq!(made.requested_capacity(), 3);
}

#[test]
fn owning_handle_is_retained_even_when_empty() {
    let rc = Rc::new(());
    struct Handle(Rc<()>);

    // SAFETY: All tickets are directly issued by the single stateless test system.
    unsafe impl Allocate for Handle {
        fn try_allocate(&self, g: AllocGoal) -> Result<LiveBlock, AllocError> {
            HostSystem.try_allocate(g)
        }
    }
    // SAFETY: The matching allocator consumes the unchanged original ticket.
    unsafe impl Release for Handle {
        unsafe fn release(&self, b: LiveBlock) {
            unsafe { HostSystem.release(b) }
        }
    }
    let v = ThinVec::<u8, _>::new_in(Handle(rc.clone()));
    assert!(Rc::ptr_eq(&v.allocator().0, &rc));
    assert_eq!(Rc::strong_count(&rc), 2);
    drop(v);
    assert_eq!(Rc::strong_count(&rc), 1);
}
