use core::{alloc::Layout, cell::Cell, mem::forget, ptr::NonNull};
use std::{
    alloc::{alloc, dealloc},
    panic::{AssertUnwindSafe, catch_unwind},
};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, LiveBlock, Release, ReserveError, ResizeRange,
    typed::{GrantPolicy, Growth, Prefix, Remainder, ReservePolicy, Tail},
    validate_resize_ranges,
};

// One 128-byte physical slot. Exact logical requests, not the slot size,
// govern release. The allocator is movable but deliberately not Clone.
#[derive(Default)]
struct Slot {
    request: Cell<Option<AllocRequest>>,
    base: Cell<Option<NonNull<u8>>>,
    bad: Cell<bool>,
    releases: Cell<usize>,
    calls: Cell<usize>,
}

#[repr(align(128))]
#[derive(Debug, PartialEq)]
struct Aligned(u8);

impl Slot {
    fn layout() -> Layout {
        Layout::new::<Aligned>()
    }
}

// SAFETY: the physical slot is allocated once per lease, never shared.
unsafe impl Allocate for Slot {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        self.calls.set(self.calls.get() + 1);
        if self.request.get().is_some() || !fits(request) {
            return Err(AllocError::exhausted());
        }
        // SAFETY: physical layout is nonempty and covers the exact request.
        let base =
            NonNull::new(unsafe { alloc(Self::layout()) }).ok_or_else(AllocError::exhausted)?;
        self.base.set(Some(base));
        self.request.set(Some(request));
        {
            // SAFETY: The fresh disjoint allocation meets the exact layout.
            Ok(unsafe { LiveBlock::issue(base, goal, goal.request().layout().size()) })
        }
    }
}

// SAFETY: no resize moves a value, requests change only on success and
// release always uses the original physical allocation layout.
unsafe impl Release for Slot {
    unsafe fn release(&self, current: LiveBlock) {
        let request = current.request();
        let base = current.pointer();

        if self.request.take() != Some(request) || self.base.take() != Some(base) {
            self.bad.set(true);
        }
        self.releases.set(self.releases.get().saturating_add(1));
        // SAFETY: caller transfers this exact live allocation.
        unsafe { dealloc(base.as_ptr(), Self::layout()) };
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_resize_ranges(current, goal, ranges)?;
        let old = current.request();
        let new = goal.request();
        let base = current.pointer();

        if self.request.get() != Some(old) || self.base.get() != Some(base) {
            return Err(AllocError::corrupt_state());
        }
        if !fits(new)
            || ranges
                .iter()
                .any(|r| r.source_offset != r.destination_offset)
        {
            return Err(AllocError::exhausted());
        }
        self.request.set(Some(new));
        // SAFETY: The unique slot now belongs to the new exact layout.
        *current = unsafe { LiveBlock::issue(base, goal, new.layout().size()) };
        Ok(())
    }
}

fn fits(request: AllocRequest) -> bool {
    request.layout().size() <= Slot::layout().size()
        && request.layout().align() <= Slot::layout().align()
}

#[test]
fn request_follows_same_address_resize_even_after_refusal() {
    let a = Slot::default();
    let mut p = Prefix::new(&a);
    assert!(p.is_empty());
    assert_eq!(p.try_push_reserved(1u32), Err(1));
    p.try_set_capacity(2).expect("two slots");
    assert!(p.insert_copy_reserved(0, &[2, 4]));
    let base = p.as_slice().as_ptr();
    assert_eq!(p.try_set_capacity(1), Err(ReserveError::CapacityOverflow));
    p.try_set_capacity(4).expect("same address");
    assert_eq!(p.as_slice().as_ptr(), base);
    assert_eq!(
        p.try_set_capacity(33),
        Err(ReserveError::Alloc(AllocError::exhausted()))
    );
    assert_eq!(p.usable_capacity(), 4);
    assert_eq!(p.as_slice(), [2, 4]);
    assert_eq!(a.request.get().map(|r| r.layout().size()), Some(16));
    p.truncate(0);
    p.try_set_capacity(0).expect("release");
    drop(p);
    assert_eq!(a.calls.get(), 1);
    assert_eq!(a.releases.get(), 1);
    assert!(!a.bad.get());
}

#[test]
fn ownership_survives_layout_and_backend_rejection() {
    let a = Slot::default();
    let Err((error, a)) =
        Prefix::<Aligned, _>::try_with_capacity_recovering_allocator(usize::MAX, a)
    else {
        panic!("overflow")
    };
    assert_eq!(error, ReserveError::CapacityOverflow);
    assert_eq!(a.calls.get(), 0);
    let Err(error) = Prefix::try_one_in([Aligned(5), Aligned(6)], a) else {
        panic!("too large")
    };
    let parts = error.into_parts();
    assert_eq!(parts.value, [Aligned(5), Aligned(6)]);
    let p = Prefix::try_one_in(Aligned(7), &parts.allocator)
        .unwrap_or_else(|_| panic!("aligned value fits"));
    assert_eq!(p.as_slice().as_ptr().addr() % 128, 0);
    assert_eq!(p.as_slice(), [Aligned(7)]);
    drop(p);
    assert_eq!(parts.allocator.releases.get(), 1);
    assert!(!parts.allocator.bad.get());
}

#[test]
fn bad_ranges_and_either_capacity_shortfall_are_atomic() {
    let a = Slot::default();
    let b = Slot::default();
    let mut x = Prefix::new(&a);
    let mut y = Prefix::new(&b);
    x.try_set_capacity(3).expect("left");
    y.try_set_capacity(2).expect("right");
    assert!(x.insert_copy_reserved(0, &[1u64, 2, 3]));
    assert!(y.insert_copy_reserved(0, &[4, 5]));
    assert_eq!(x.insert_reserved(0, 6), Err(6));
    assert!(!y.insert_copy_reserved(1, &[7]));
    assert!(y.take_tail(3).is_none());
    for range in [0..4, 0..3, 0..1, 0..usize::MAX] {
        assert!(!x.exchange_reserved(range, &mut y));
        assert_eq!(x.as_slice(), [1, 2, 3]);
        assert_eq!(y.as_slice(), [4, 5]);
    }
    assert!(x.exchange_reserved(1..3, &mut y));
    assert_eq!(x.as_slice(), [1, 4, 5]);
    assert_eq!(y.as_slice(), [2, 3]);
    drop(x);
    drop(y);
    for slot in [&a, &b] {
        assert_eq!(slot.calls.get(), 1);
        assert_eq!(slot.releases.get(), 1);
        assert!(!slot.bad.get());
    }
}

#[test]
fn cursors_transfer_only_live_slots_without_allocating() {
    let a = Slot::default();
    let mut p = Prefix::new(&a);
    p.try_set_capacity(5).expect("five");
    assert!(p.insert_copy_reserved(0, &[1, 2, 3, 4, 5]));
    let base = p.as_slice().as_ptr();
    let mut tail = p.take_tail(2).expect("valid tail");
    assert_eq!(tail.next(), Some(3));
    assert_eq!(tail.next_back(), Some(5));
    assert_eq!(tail.len(), 1);
    forget(tail);
    p.try_push_reserved(6).expect("space");
    assert_eq!(base, p.as_slice().as_ptr());
    let mut iter = p.into_remainder();
    assert_eq!(iter.next_back(), Some(6));
    assert_eq!(iter.next(), Some(1));
    assert_eq!(iter.next(), Some(2));
    assert_eq!(iter.next_back(), None);
    assert_eq!(a.releases.get(), 0);
    drop(iter);
    assert_eq!(a.calls.get(), 1);
    assert_eq!(a.releases.get(), 1);
    assert!(!a.bad.get());
}

struct Record<'a> {
    order: &'a Cell<usize>,
    id: usize,
}

impl Drop for Record<'_> {
    fn drop(&mut self) {
        self.order.set(self.order.get() * 10 + self.id);
        assert_ne!(self.id, 2);
    }
}

#[test]
fn truncate_unwind_keeps_only_the_unprocessed_prefix() {
    let order = Cell::new(0);
    let a = Slot::default();
    let mut p = Prefix::new(&a);
    p.try_set_capacity(3).expect("fit");
    for id in 1..=3 {
        assert!(p.try_push_reserved(Record { order: &order, id }).is_ok());
    }
    assert!(catch_unwind(AssertUnwindSafe(|| p.truncate(0))).is_err());
    assert_eq!(order.get(), 32);
    assert_eq!(p.len(), 1);
    assert_eq!(p.as_slice()[0].id, 1);
    drop(p);
    assert_eq!(order.get(), 321);
    assert_eq!(a.releases.get(), 1);
    assert!(!a.bad.get());
}

#[test]
fn owners_and_cursors_follow_their_endpoint() {
    type Endpoint = &'static (dyn Release + Send + Sync);
    fn check<T: Send + Sync + Unpin>() {}
    check::<Prefix<u32, Endpoint>>();
    check::<Remainder<u32, Endpoint>>();
    check::<Tail<'static, u32, Endpoint>>();
}

#[test]
fn largest_legal_request_saturates_the_preference_not_the_need() {
    let max = isize::MAX as usize / size_of::<[u64; 3]>();
    for growth in [Growth::Minimum, Growth::Doubling, Growth::ThreeHalves] {
        let policy = ReservePolicy::new(growth, GrantPolicy::Exact);
        assert_eq!(policy.target::<[u64; 3]>(max, max - 1), Ok(max));
        assert_eq!(
            policy.target::<[u64; 3]>(max + 1, max),
            Err(ReserveError::CapacityOverflow)
        );
        assert_eq!(policy.target::<()>(usize::MAX, 0), Ok(usize::MAX));
        assert_eq!(policy.target::<u64>(0, 0), Ok(0));
    }
}
