use std::{alloc::Layout, mem::size_of, num::NonZeroUsize, ptr::NonNull, sync::Mutex};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, Domain, DomainMember, DomainRef, InPlaceResize,
    Inspect, LiveBlock, Release, ResizeRange, TaggedDomainRef, prove_same_domain,
};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

#[derive(Clone, Copy, PartialEq)]
struct Reject;

enum Output {}

#[derive(Clone, Copy, PartialEq)]
enum Owner {
    Source,
    Destination,
}

// Test-only logical owner model. Invalid records never reach an unsafe method.
#[derive(Clone, Copy)]
struct Record<'a> {
    endpoint: &'a dyn DomainMember,
    owner: Owner,
    pointer: NonNull<u8>,
    request: AllocRequest,
}

impl Record<'_> {
    fn accepts(&self, candidate: Self) -> bool {
        prove_same_domain(self.endpoint, candidate.endpoint).is_some()
            && self.owner == candidate.owner
            && self.pointer == candidate.pointer
            && self.request == candidate.request
    }
}

// SAFETY: This ZST returns no live allocations, even on identical copies.
unsafe impl Allocate for Reject {
    fn try_allocate(&self, _: AllocGoal) -> Result<LiveBlock, AllocError> {
        Err(AllocError::exhausted())
    }
}

// SAFETY: No live block exists in this domain.
unsafe impl Release for Reject {
    unsafe fn release(&self, _: LiveBlock) {}
}

fn request(size: usize, align: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(size, align).expect("layout")).expect("request")
}

fn model(records: usize) -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 128,
        max_alignment: 16,
        max_metadata_records: records,
    })
    .expect("model")
}

#[test]
fn proof_binds_actual_roots_even_for_zst_and_borrowed_or_erased_endpoints() {
    // Not Copy, Clone, Send or Sync: no value of this type enters the handle.
    type Input = Mutex<*mut ()>;

    fn copy_send_sync<T: Copy + Send + Sync>() {}

    copy_send_sync::<TaggedDomainRef<'_, Reject, Input>>();
    assert_eq!(
        size_of::<TaggedDomainRef<'_, Reject, Input>>(),
        size_of::<&Reject>()
    );
    assert_eq!(size_of::<DomainRef<'_, Reject>>(), size_of::<&Reject>());
    assert_ne!(size_of::<Domain<Reject>>(), 0);
    let allocator = Reject;
    let first = Domain::new(allocator);
    let other = Domain::new(allocator);
    let mut member = first.handle().tagged::<Input>();
    let member_ref = &mut member;
    let peer = first.handle().tagged::<Output>();
    let dynamic: &dyn DomainMember = &peer;
    assert!(prove_same_domain(&member_ref, &dynamic).is_some());
    assert!(prove_same_domain(dynamic, &first.handle()).is_some());
    assert!(prove_same_domain(dynamic, &other.handle().tagged::<Output>()).is_none());
    let erased: &dyn Release = dynamic;
    let reanchored = Domain::new(erased);
    assert!(prove_same_domain(&reanchored.handle(), &reanchored.handle()).is_some());
    assert!(prove_same_domain(&reanchored.handle(), dynamic).is_none());
    assert!(prove_same_domain(&reanchored.handle(), &Domain::new(erased).handle()).is_none());

    let mut slot = Domain::new(allocator);
    for _ in 0..4 {
        assert!(prove_same_domain(&slot.handle(), &slot.handle()).is_some());
        assert!(prove_same_domain(&slot.handle(), &peer).is_none());
        slot = Domain::new(allocator);
    }
}

fn exercise<A: InPlaceResize + Inspect>(
    allocator: &A,
    model: &ModelAllocator,
    failing: AllocRequest,
) {
    let root = Domain::new(allocator);
    let src = root.handle().tagged::<Owner>();
    let handle = root.handle().tagged::<Output>();
    let dst: &dyn DomainMember = &handle;
    let unrelated = Domain::new(allocator);
    let old = request(8, 8);
    let grown = request(16, 8);
    let new = request(32, 16);
    let mut p = src.try_allocate(old.exact()).expect("allocated");
    // SAFETY: The live block contains eight writable bytes and has one owner.
    unsafe { p.pointer().cast::<[u8; 8]>().as_ptr().write(*b"abcdefgh") };
    let before = Record {
        endpoint: &src,
        owner: Owner::Source,
        pointer: p.pointer(),
        request: old,
    };
    assert!(before.accepts(Record {
        endpoint: dst,
        ..before
    }));
    assert!(!before.accepts(Record {
        endpoint: &unrelated.handle(),
        ..before
    }));
    assert!(!before.accepts(Record {
        request: request(8, 4),
        ..before
    }));
    assert!(!before.accepts(Record {
        request: request(7, 8),
        ..before
    }));
    let mut live = Record {
        endpoint: dst,
        owner: Owner::Destination,
        ..before
    };
    assert!(!live.accepts(before));

    // SAFETY: The destination accepted the unique live allocation, same root and request.
    unsafe { handle.try_resize_in_place(&mut p, grown.exact()) }.expect("prefix growth");
    live.request = grown;
    assert!(!live.accepts(Record {
        request: old,
        ..live
    }));
    assert_eq!(model.inspect_stats().live_requested_bytes(), Some(16));
    assert_eq!(handle.inspect_stats(), allocator.inspect_stats());
    let ranges = [
        ResizeRange {
            source_offset: 0,
            destination_offset: 4,
            len: 4,
        },
        ResizeRange {
            source_offset: 4,
            destination_offset: 0,
            len: 4,
        },
    ];
    // SAFETY: The first eight initialized bytes are covered by two disjoint mappings
    // fitting both layouts. A failure must not change their values or ownership.
    assert!(unsafe { dst.try_resize(&mut p, failing.exact(), &ranges) }.is_err());
    assert!(live.accepts(Record {
        endpoint: &src,
        pointer: p.pointer(),
        request: grown,
        ..live
    }));
    assert_eq!(model.inspect_stats().live_requested_bytes(), Some(16));
    // SAFETY: The failed operation preserved the unique initialized prefix and exact request.
    assert_eq!(
        unsafe { p.pointer().cast::<[u8; 8]>().as_ptr().read() },
        *b"abcdefgh"
    );
    // SAFETY: Identical mappings on the same live block; no references escape the read.
    unsafe { dst.try_resize(&mut p, new.exact(), &ranges) }.expect("moving resize");
    assert_ne!(p.pointer(), live.pointer);
    let retired = live;
    live.pointer = p.pointer();
    live.request = new;
    assert!(!live.accepts(retired));
    assert!(!live.accepts(Record {
        pointer: retired.pointer,
        ..live
    }));
    assert!(!live.accepts(Record {
        request: grown,
        ..live
    }));
    assert_eq!(model.inspect_stats().live_requested_bytes(), Some(32));
    // SAFETY: Complete byte mappings initialized exactly the first eight bytes.
    assert_eq!(
        unsafe { p.pointer().cast::<[u8; 8]>().as_ptr().read() },
        *b"efghabcd"
    );
    assert!(live.accepts(Record {
        endpoint: &src,
        ..live
    }));
    // SAFETY: Both handles use the exact same endpoint; only the new record is live.
    unsafe { src.release(p) };
    assert_eq!(model.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn override_preserves_the_only_metadata_slot_across_domain_handles() {
    // The default allocate-copy-release helper would require a second slot.
    let inner = model(1);
    exercise(&inner, &inner, request(256, 8));
}

#[test]
fn default_resize_preserves_owner_across_injected_failure_then_moves() {
    let inner = model(2);
    let faults = FaultInjectingAllocator::new(&inner, NonZeroUsize::new(2));
    exercise(&faults, &inner, request(32, 16));
    assert_eq!(faults.requests_seen(), 3);
    assert_eq!(inner.inspect_stats().live_blocks(), Some(0));
}
