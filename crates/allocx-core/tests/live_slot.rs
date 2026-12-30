use core::{alloc::Layout, cell::Cell, num::NonZeroUsize, ptr::NonNull};
use std::{
    alloc::{alloc, dealloc},
    panic::{AssertUnwindSafe, catch_unwind},
};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, Domain, DomainMember, ExactOnly, LiveBlock,
    LiveSlot, OwnedBlock, Release, prove_same_domain,
    typed::{GrantPolicy, Prefix},
};

#[derive(Clone, Copy)]
enum Next {
    Success,
    Refuse,
    Unwind,
}

struct Host {
    next: Cell<Next>,
    staged_attempts: Cell<usize>,
    staged_ceiling: Cell<Option<NonZeroUsize>>,
    zero_goal: Cell<Option<AllocGoal>>,
    slot_returns: Cell<usize>,
    value_issues: Cell<usize>,
    value_returns: Cell<usize>,
    last_request: Cell<Option<AllocRequest>>,
}

impl Host {
    fn new() -> Self {
        Self {
            next: Cell::new(Next::Success),
            staged_attempts: Cell::new(0),
            staged_ceiling: Cell::new(None),
            zero_goal: Cell::new(None),
            slot_returns: Cell::new(0),
            value_issues: Cell::new(0),
            value_returns: Cell::new(0),
            last_request: Cell::new(None),
        }
    }

    fn unwind() {
        panic!("injected unwind before pointer publication");
    }

    fn allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        match self.next.replace(Next::Success) {
            Next::Success => {}
            Next::Refuse => return Err(AllocError::exhausted()),
            Next::Unwind => Self::unwind(),
        }
        // SAFETY: Valid nonzero layout, returned intact until its exact free.
        NonNull::new(unsafe { alloc(*request.layout()) }).ok_or_else(AllocError::exhausted)
    }

    unsafe fn deallocate(&self, pointer: NonNull<u8>, request: AllocRequest) {
        self.last_request.set(Some(request));
        // SAFETY: Both came from the same unique live record from this Host.
        unsafe { dealloc(pointer.as_ptr(), *request.layout()) }
    }
}

// SAFETY: Return disjoint, exactly sized allocations. Rejection and unwind
// both precede the heap call, and an empty slot has no ownership to roll back.
unsafe impl Allocate for Host {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.value_issues.set(self.value_issues.get() + 1);
        let request = goal.request();
        let pointer = self.allocate(request)?;
        // SAFETY: Fresh exclusive allocation with the original exact bounds.
        Ok(unsafe { LiveBlock::issue(pointer, goal, request.layout().size()) })
    }

    fn try_allocate_zeroed(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.zero_goal.set(Some(goal));
        let request = goal.request();
        let pointer = self.allocate(request)?;
        let bytes = request.layout().size();
        // SAFETY: The exact grant is the unique fresh allocation; initialize
        // every granted byte before handing its sole receipt to the caller.
        unsafe {
            pointer.as_ptr().write_bytes(0, bytes);
            Ok(LiveBlock::issue(pointer, goal, bytes))
        }
    }

    unsafe fn try_allocate_into(
        &self,
        request: AllocRequest,
        ceiling: Option<NonZeroUsize>,
        slot: &mut LiveSlot,
    ) -> Result<(), AllocError> {
        self.staged_attempts.set(self.staged_attempts.get() + 1);
        self.staged_ceiling.set(ceiling);
        // SAFETY: The caller's slot is vacant, with exact length always authorized.
        let staged = unsafe { slot.prepare(request, request.layout().size()) };
        let pointer = self.allocate(request)?;
        // SAFETY: The pointer is fresh and publication is the last action.
        unsafe { staged.publish(pointer) };
        Ok(())
    }
}

// SAFETY: Every release uses the unique live record with its exact request.
unsafe impl Release for Host {
    unsafe fn release(&self, current: LiveBlock) {
        self.value_returns.set(self.value_returns.get() + 1);
        // SAFETY: Same issuing endpoint and current record.
        unsafe { self.deallocate(current.pointer(), current.request()) };
    }

    unsafe fn release_from(&self, slot: &mut LiveSlot) {
        self.slot_returns.set(self.slot_returns.get() + 1);
        // SAFETY: The original record is held in this slot and is consumed once.
        unsafe { slot.retire_with(|pointer, request| self.deallocate(pointer, request)) };
    }
}

fn request(size: usize, align: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(size, align).expect("valid layout"))
        .expect("nonzero size")
}

fn inspect(slot: &LiveSlot, request: AllocRequest) -> NonNull<u8> {
    let record = slot.as_record().expect("live");
    let pointer = slot.pointer().expect("published base");
    assert_eq!(pointer, record.pointer());
    assert_eq!(record.request(), request);
    assert_eq!(record.granted_len(), request.layout().size());
    pointer
}

#[test]
fn staging_does_not_publish_on_error_unwind_or_occupied_refusal() {
    let host = Host::new();
    let endpoint: &dyn Release = &host;
    let mut slot = LiveSlot::new();
    assert_eq!(size_of::<LiveSlot>(), 4 * size_of::<usize>());
    assert_eq!(size_of::<OwnedBlock<&Host>>(), 5 * size_of::<usize>());
    let rejected = request(17, 8);
    host.next.set(Next::Refuse);
    assert_eq!(
        slot.try_allocate_with(endpoint, rejected.exact()),
        Err(AllocError::exhausted())
    );
    assert!(slot.is_empty() && slot.pointer().is_none() && slot.as_record().is_none());

    let unwound = request(24, 16);
    host.next.set(Next::Unwind);
    let unwound = catch_unwind(AssertUnwindSafe(|| {
        let _ = slot.try_allocate_with(endpoint, unwound.exact());
    }));
    assert!(unwound.is_err());
    assert!(slot.is_empty() && slot.take().is_none() && slot.as_record_mut().is_none());

    let live = request(13, 64);
    slot.try_allocate_with(endpoint, live.with_ceiling(25).expect("bounded"))
        .expect("fresh issuance, exact grant");
    let pointer = inspect(&slot, live);
    assert_eq!(
        slot.try_allocate_with(endpoint, rejected.exact()),
        Err(AllocError::corrupt_state())
    );
    assert_eq!(inspect(&slot, live), pointer);
    assert_eq!(host.staged_attempts.get(), 3);
    // SAFETY: Only the first successful request has a record and there are
    // no initialized typed values or outstanding references.
    unsafe { endpoint.release_from(&mut slot) };
    assert!(slot.is_empty());
    assert_eq!(host.last_request.get(), Some(live));
    assert_eq!(host.slot_returns.get(), 1);

    slot.try_allocate_with(endpoint, rejected.exact())
        .expect("the same slot can store a different request");
    assert_eq!(inspect(&slot, rejected).as_ptr().align_offset(8), 0);
    // SAFETY: Current slot generation, not the pointer from the prior one.
    unsafe { endpoint.release_from(&mut slot) };
    assert!(slot.is_empty());
    assert_eq!(host.last_request.get(), Some(rejected));
}

#[test]
fn owned_block_and_shared_references_keep_slot_dispatch() {
    let host = Host::new();
    let endpoint: &dyn Release = &host;
    let req = request(48, 8);
    let mut block = OwnedBlock::try_new(&endpoint, req).expect("through forwarding");
    block.bytes_mut()[47].write(17);
    // SAFETY: Initialization took place through this exclusive owner.
    assert_eq!(unsafe { block.bytes_mut()[47].assume_init() }, 17);
    drop(block);
    assert_eq!(
        (host.staged_attempts.get(), host.slot_returns.get()),
        (1, 1)
    );
    assert_eq!((host.value_issues.get(), host.value_returns.get()), (0, 0));
}

#[test]
fn scoped_views_and_value_storage_preserve_one_generation() {
    let host = Host::new();
    let a = Domain::new(&host);
    let b = Domain::new(&host);
    let first = a.handle();
    let other = b.handle();
    assert!(prove_same_domain(&first, &other).is_none());
    assert!(prove_same_domain(&first, &a.handle()).is_some());

    let r = request(31, 8);
    let owned = first.try_allocate(r.exact()).expect("value compatibility");
    let mut slot = LiveSlot::from_record(owned);
    inspect(&slot, r);
    // SAFETY: Forwarding through another handle from the same anchor.
    unsafe { a.handle().release_from(&mut slot) };
    assert!(slot.is_empty());

    let r = request(37, 16);
    slot.try_allocate_with(&first, r.exact()).expect("slot");
    let next = request(43, 64);
    // SAFETY: Only the current borrowed record is replaced. No bytes are initialized.
    unsafe { first.try_resize(slot.as_record_mut().expect("live"), next.exact(), &[]) }
        .expect("same logical domain, replacement updated the slot");
    inspect(&slot, next);
    let remaining = slot.take().expect("unique final generation");
    assert!(slot.is_empty());
    // SAFETY: The record was removed from the slot, not duplicated.
    unsafe { a.handle().release(remaining) };
    assert_eq!(host.last_request.get(), Some(next));
    assert_eq!(
        (host.staged_attempts.get(), host.slot_returns.get()),
        (1, 1)
    );
    assert_eq!((host.value_issues.get(), host.value_returns.get()), (2, 2));
}

#[test]
fn typed_owner_uses_slot_issuance_and_exact_only_preserves_direct_retirement() {
    let host = Host::new();
    let endpoint: &dyn Release = &host;
    let owner =
        Prefix::<u64, _>::try_with_grant(7, ExactOnly::new(endpoint), GrantPolicy::AllowExcess)
            .expect("exactly seven");
    let layout = Layout::array::<u64>(7).expect("seven elements");
    assert_eq!(owner.requested_bytes(), layout.size());
    assert_eq!(owner.granted_bytes(), layout.size());
    assert_eq!(host.staged_attempts.get(), 1);
    assert_eq!(host.value_issues.get(), 0);
    drop(owner.into_remainder());
    assert_eq!(host.slot_returns.get(), 1);
    assert_eq!(host.value_returns.get(), 0);
    assert_eq!(
        host.last_request.get(),
        Some(AllocRequest::try_new(layout).expect("nonzero"))
    );
}

#[test]
fn tagged_members_forward_zero_and_slot_hooks_to_the_complete_issuer() {
    let host = Host::new();
    let root = Domain::new(&host);
    let first = root.handle().tagged::<u8>();
    let peer = root.handle().tagged::<u16>();
    let erased: &dyn DomainMember = &first;
    let r = request(9, 8);
    let goal = r.with_ceiling(24).expect("bounded");
    let zero = erased.try_allocate_zeroed(goal).expect("zero hook");
    assert_eq!(host.zero_goal.take(), Some(goal));
    assert_eq!(zero.request(), r);
    assert_eq!(zero.granted_len(), 9);
    // SAFETY: The whole nine-byte grant is initialized and exclusively owned.
    assert_eq!(unsafe { zero.pointer().cast::<[u8; 9]>().read() }, [0; 9]);
    // SAFETY: Same anchor and original exact request; no borrows survive.
    unsafe { peer.release(zero) };
    host.next.set(Next::Refuse);
    assert_eq!(
        erased.try_allocate_zeroed(goal).err(),
        Some(AllocError::exhausted())
    );
    assert_eq!(host.zero_goal.take(), Some(goal));
    assert_eq!(host.value_issues.get(), 0);
    assert_eq!(host.value_returns.get(), 1);

    let mut slot = LiveSlot::new();
    slot.try_allocate_with(erased, goal).expect("direct slot");
    assert_eq!(host.staged_ceiling.get(), NonZeroUsize::new(24));
    inspect(&slot, r);
    // SAFETY: Same anchor and slot; only this current generation is retired.
    unsafe { peer.release_from(&mut slot) };
    assert!(slot.is_empty());
    assert_eq!(
        (host.staged_attempts.get(), host.slot_returns.get()),
        (1, 1)
    );
    assert_eq!((host.value_issues.get(), host.value_returns.get()), (0, 1));
    assert_eq!(host.last_request.get(), Some(r));
}
