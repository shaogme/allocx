use core::{
    alloc::Layout,
    cell::Cell,
    mem::{MaybeUninit, size_of},
    ptr::NonNull,
    slice::from_ref,
};
use std::{
    alloc::{alloc, dealloc},
    panic::{AssertUnwindSafe, catch_unwind},
};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, BackendDomain, LiveBlock, LiveSlot, Metadata,
    Page, Release, ResizeRange, Trim, TrimReport,
};
use allocx_index::Directory;
use allocx_quota::{Book, BudgetLimits, Quota, QuotaLimits};
use allocx_slab::{
    Allocated, Borrowed, Budget, BudgetedDirectory, BudgetedPages, CloseOutcome, IndexedPlan,
    InitStage, Inline, PageLayout, Slab, SlabOptions, StorageKind,
};

#[cfg(feature = "inspect-ext")]
use allocx_core::{
    Inspect, InspectOutput,
    diagnostics::{DiagnosticRequest, Reading},
};
#[cfg(feature = "inspect-ext")]
use allocx_slab::diag::{REQUESTED, WASTE};

#[cfg(feature = "window")]
use allocx_buffer::BufferSource;
#[cfg(feature = "window")]
use allocx_slab::{WindowPlan, WindowSlab};
#[cfg(feature = "window")]
use allocx_source::Extent;

#[repr(align(64))]
struct Bytes([MaybeUninit<u8>; 2048]);

struct Heap;

struct ValueOnly<'a>(&'a dyn Release);

#[derive(Default)]
struct Single {
    before_acquire: Cell<Option<fn()>>,
    failure: Cell<Option<AllocError>>,
    calls: Cell<usize>,
    block: Cell<Option<(NonNull<u8>, AllocRequest)>>,
    returns: Cell<usize>,
    mismatch: Cell<bool>,
}

fn single() -> SlabOptions {
    SlabOptions {
        slot_size: 80,
        slot_align: 16,
        slab_size: 128,
    }
}

fn request(size: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(size, 1).expect("layout")).expect("nonzero")
}

// SAFETY: The global test heap supplies fresh disjoint stable blocks.
unsafe impl Allocate for Heap {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        // SAFETY: The request guarantees a nonzero aligned layout.
        let pointer =
            NonNull::new(unsafe { alloc(*request.layout()) }).ok_or(AllocError::exhausted())?;
        // SAFETY: This host block is fresh and covers its exact request.
        Ok(unsafe { LiveBlock::issue(pointer, goal, request.layout().size()) })
    }
}

// SAFETY: Same heap and exact issuing request.
unsafe impl Release for Heap {
    unsafe fn release(&self, block: LiveBlock) {
        let request = block.request();
        let pointer = block.pointer();
        // SAFETY: The unique block is paired with this exact request by C5.
        unsafe { dealloc(pointer.as_ptr(), *request.layout()) };
    }
}

// SAFETY: This view preserves the underlying endpoint and complete record.
unsafe impl Allocate for ValueOnly<'_> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.0.try_allocate(goal)
    }
}

// SAFETY: Retirement forwards the unchanged record to the issuing endpoint.
unsafe impl Release for ValueOnly<'_> {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: The caller supplies the live record issued through this view.
        unsafe { self.0.release(current) };
    }
}

// SAFETY: The fixture allows only one outstanding heap block per instance.
unsafe impl Allocate for Single {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        self.calls.set(self.calls.get() + 1);
        if let Some(callback) = self.before_acquire.take() {
            callback();
        }
        if let Some(error) = self.failure.take() {
            return Err(error);
        }
        if self.block.get().is_some() {
            return Err(AllocError::exhausted());
        }
        let ptr = Heap.try_allocate(request.exact())?;
        self.block.set(Some((ptr.pointer(), request)));
        Ok(ptr)
    }
}

// SAFETY: The exact original owner is forwarded without allocating or unwinding.
unsafe impl Release for Single {
    unsafe fn release(&self, block: LiveBlock) {
        let request = block.request();
        let pointer = block.pointer();
        self.returns.set(self.returns.get() + 1);
        if self.block.take() != Some((pointer, request)) {
            self.mismatch.set(true);
            return;
        }
        // SAFETY: Return the sole original receipt, not the observation tuple.
        unsafe { Heap.release(block) };
    }
}

#[test]
fn exact_layout_limits_and_small_direct_pages() {
    let options = single();
    assert_eq!(
        IndexedPlan::try_new(options, 0).err(),
        Some(AllocError::metadata_exhausted())
    );
    assert!(IndexedPlan::try_new(options, Directory::limit() + 1).is_err());
    let plan = IndexedPlan::try_new(options, 17).expect("representable");
    assert_eq!(plan.limit(), 17);
    assert_eq!(plan.page_layout().slots(), 1);
    assert_eq!(plan.page_layout().level_words(0), Some(1));
    assert_eq!(plan.page_layout().level_words(1), None);
    assert_eq!(plan.page_layout().stride(), 80);
    let slab = Slab::try_indexed_in(Heap, options, Inline::<17>::new()).expect("inline");
    let usage = slab.metadata_usage();
    assert_eq!(usage.kind, StorageKind::Inline);
    assert_eq!(usage.limit, 17);
    assert_eq!(usage.directory, plan.directory_layout());
    assert_eq!(usage.reserved_bytes, usage.directory.size());
    assert_eq!(usage.external_bytes, 0);
    assert_eq!(usage.handle_bytes, size_of::<Slab<Heap, Inline<17>>>());
    assert_eq!(usage.pages, 0);
    assert_eq!(usage.retained_bytes, 0);
    let direct = PageLayout::try_new(SlabOptions {
        slot_size: 1,
        slot_align: 1,
        slab_size: 128,
    })
    .expect("byte");
    if usize::BITS == 64 {
        assert_eq!(direct.slots(), 104);
        assert_eq!(direct.bitmap_words(), 2);
        assert_eq!(direct.summary_levels(), 0);
        assert_eq!(direct.data_offset(), 24);
    }
}

#[test]
fn borrowed_budget_failures_return_full_untouched_input() {
    let mut backing = Bytes([MaybeUninit::new(0x5A); 2048]);
    let a = Single::default();
    let layout = IndexedPlan::try_new(single(), 17)
        .expect("plan")
        .directory_layout();
    let short = layout.size() - 1;
    for start in [0, 1] {
        let len = if start == 0 { short } else { layout.size() };
        let original = &mut backing.0[start..start + len];
        let addr = original.as_ptr();
        let e = Slab::try_indexed_in(&a, single(), Borrowed::new(17, original))
            .err()
            .expect("bad budget");
        if start == 0 {
            assert_eq!(e.stage(), InitStage::Buffer);
            assert_eq!(
                e.budget(),
                Some(Budget {
                    required: layout.size(),
                    supplied: short
                })
            );
            assert_eq!(e.alloc_error(), AllocError::metadata_exhausted());
        } else {
            assert_eq!(e.stage(), InitStage::Alignment);
            assert_eq!(
                e.budget(),
                Some(Budget {
                    required: layout.align(),
                    supplied: 1
                })
            );
            assert_eq!(e.alloc_error(), AllocError::unsupported_layout());
        }
        let (upstream, token) = e.into_parts();
        assert_eq!(upstream.calls.get(), 0);
        let bytes = token.into_buffer();
        assert_eq!(bytes.as_ptr(), addr);
        assert_eq!(bytes.len(), len);
        // SAFETY: The initialized bytes were rejected before binding.
        assert!(bytes.iter().all(|b| unsafe { b.assume_init() } == 0x5A));
    }
}

#[test]
fn borrowed_tables_survive_engine_moves_busy_close_and_trim_regrowth() {
    let mut bytes = Bytes([MaybeUninit::new(0xA5); 2048]);
    let data = &mut bytes.0[64..];
    let original = data.as_ptr();
    let slab = Slab::try_indexed_in(Heap, single(), Borrowed::new(17, data)).expect("bind");
    let usage = slab.metadata_usage();
    assert_eq!(usage.kind, StorageKind::Borrowed);
    assert_eq!(usage.external_bytes, 2048 - 64);
    let r = request(80);
    let mut ptrs = Vec::new();
    for i in 0..17 {
        let p = slab
            .try_allocate(r.exact())
            .expect("more than sixteen positions");
        // SAFETY: Distinct newly acquired slot.
        unsafe { p.pointer().write(i) };
        ptrs.push(p);
    }
    assert_eq!(
        slab.try_allocate(r.exact()).err(),
        Some(AllocError::metadata_exhausted())
    );
    let first = ptrs.remove(0);
    let addr = first.pointer();
    // SAFETY: Return only the slot removed from the model.
    unsafe { slab.release(first) };
    let CloseOutcome::Busy(mut slab) = slab.try_into_parts() else {
        panic!("still live")
    };
    assert_eq!(slab.page_count(), 17);
    let same = slab.try_allocate(r.exact()).expect("reuse even at limit");
    assert_eq!(same.pointer(), addr);
    // SAFETY: Unique newly reacquired slot.
    unsafe { slab.release(same) };
    assert_eq!(slab.try_trim(1), Ok(TrimReport::new(128, 1)));
    for (i, ptr) in ptrs.into_iter().enumerate() {
        // SAFETY: No freed page in this list; each stored byte is still live.
        unsafe {
            assert_eq!(ptr.pointer().read(), i as u8 + 1);
            slab.release(ptr);
        }
    }
    assert_eq!(slab.try_trim(usize::MAX), Ok(TrimReport::new(2048, 16)));
    let new = slab.try_allocate(r.exact()).expect("directory still bound");
    // SAFETY: Only slot of the new page, exact request.
    unsafe { slab.release(new) };
    let CloseOutcome::Released((_, m)) = slab.try_into_parts() else {
        panic!("idle")
    };
    let recovered = m.into_buffer();
    assert_eq!(recovered.as_ptr(), original);
    assert_eq!(recovered.len(), usage.reserved_bytes);
    // SAFETY: Prefix before the supplied buffer and unused suffix were never touched.
    unsafe {
        assert_eq!(recovered[usage.directory.size()].assume_init(), 0xA5);
        assert_eq!(bytes.0[63].assume_init(), 0xA5);
    }
}

#[test]
fn paired_allocator_failure_preserves_namespace_and_recoverable_owners() {
    let pages = Single::default();
    let metadata = Single::default();
    let backend = AllocError::backend(BackendDomain::posix_errno(), 12);
    metadata.failure.set(Some(backend));
    // SAFETY: Independent Single instances issue disjoint heap blocks.
    let error =
        unsafe { Slab::try_indexed_allocated_in(&pages, single(), Allocated::new(0, &metadata)) }
            .err()
            .expect("zero limit");
    assert_eq!(error.stage(), InitStage::Capacity);
    assert_eq!(metadata.calls.get(), 0);
    // SAFETY: Same independent disjoint issuing domains.
    let error =
        unsafe { Slab::try_indexed_allocated_in(&pages, single(), Allocated::new(1, &metadata)) }
            .err()
            .expect("injected");
    assert_eq!(error.stage(), InitStage::Metadata);
    assert_eq!(error.alloc_error(), backend);
    let (pages, policy) = error.into_parts();
    assert_eq!(pages.calls.get(), 0);
    assert_eq!(metadata.returns.get(), 0);
    // SAFETY: Retry the original pairing with its disjoint endpoints.
    let mut slab =
        unsafe { Slab::try_indexed_allocated_in(pages, single(), policy) }.expect("retry");
    let usage = slab.metadata_usage();
    assert_eq!(usage.kind, StorageKind::Allocated);
    assert_eq!(usage.directory.size(), usage.external_bytes);
    assert_eq!(
        *metadata.block.get().expect("table").1.layout(),
        usage.directory
    );
    pages.failure.set(Some(backend));
    let r = request(16);
    assert_eq!(slab.try_allocate(r.exact()).err(), Some(backend));
    assert_eq!(slab.page_count(), 0);
    for _ in 0..3 {
        let mut p = slab.try_allocate(r.exact()).expect("new page");
        assert_eq!(
            slab.try_allocate(r.exact()).err(),
            Some(AllocError::metadata_exhausted())
        );
        let new = request(65);
        // SAFETY: There are no live values; commit the new request before release.
        unsafe {
            let addr = p.pointer();
            slab.try_resize(&mut p, new.exact(), &[])
                .expect("reuse slot");
            assert_eq!(p.pointer(), addr);
            slab.release(p);
        }
        assert_eq!(slab.try_trim(usize::MAX), Ok(TrimReport::new(128, 1)));
        assert_eq!(metadata.returns.get(), 0);
    }
    assert_eq!(pages.calls.get(), 4);
    assert_eq!(pages.returns.get(), 3);
    assert!(!pages.mismatch.get());
    let CloseOutcome::Released((_, policy)) = slab.try_into_parts() else {
        panic!("idle")
    };
    let metadata = policy.into_allocator();
    assert_eq!(metadata.calls.get(), 2);
    assert_eq!(metadata.returns.get(), 1);
    assert!(!metadata.mismatch.get());
}

#[test]
fn dropping_live_engine_still_releases_separate_table_once() {
    use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline as Roots};
    use allocx_buffer::BufferSource;

    #[repr(align(128))]
    struct Backing([MaybeUninit<u8>; 128]);

    let mut memory = Backing([MaybeUninit::uninit(); 128]);
    let geometry = Geometry::try_new(
        BuddyOptions {
            root_order: 7,
            min_order: 4,
        },
        1,
    )
    .expect("single root");
    let pages = Buddy::try_new_in(
        BufferSource::new(&mut memory.0),
        geometry,
        Roots::<1, 2, 4>::new(),
    )
    .expect("stack-backed domain");
    let metadata = Single::default();
    // SAFETY: The stack-backed data pages cannot alias the heap metadata.
    let slab =
        unsafe { Slab::try_indexed_allocated_in(&pages, single(), Allocated::new(1, &metadata)) }
            .expect("bound");
    let _live = slab
        .try_allocate(request(2).exact())
        .expect("one live block");
    drop(slab);
    assert_eq!(metadata.returns.get(), 1);
    assert!(!metadata.mismatch.get());
    // The separate domain still has one outstanding page. Destroying its
    // stack-backed storage ends the fixture without fabricating a release.
    assert_eq!(pages.live_blocks(), 1);
}

fn aligned_request(bytes: usize, align: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(bytes, align).expect("layout")).expect("nonzero")
}

fn compact(page: usize) -> SlabOptions {
    SlabOptions {
        slot_size: 25,
        slot_align: 8,
        slab_size: page,
    }
}

#[cfg(feature = "inspect-ext")]
fn check_bytes(slab: &impl Inspect, live: usize, requested: usize) {
    let mut nodes = [None];
    let mut fields = [None; 2];
    let definitions = [WASTE, REQUESTED];
    let mut output = InspectOutput::with_diagnostics(
        &mut nodes,
        &mut [],
        &mut fields,
        DiagnosticRequest::selected(&definitions),
    )
    .expect("diagnostic buffers");
    output.capture(slab);
    let metrics = output.diagnostics();
    assert_eq!(
        output.nodes()[0].expect("Slab").stats().live_blocks(),
        Some(live)
    );
    let waste = metrics[0].expect("live waste").value;
    let sum = metrics[1].expect("request sum").value;
    #[cfg(feature = "diagnostic-events")]
    {
        assert_eq!(waste, Reading::Exact(live * 32 - requested));
        assert_eq!(sum, Reading::Exact(requested));
    }
    #[cfg(not(feature = "diagnostic-events"))]
    {
        use allocx_core::diagnostics::Reason;
        assert_eq!(
            waste,
            Reading::Bounds {
                low: live * 7,
                high: live * 31
            }
        );
        assert_eq!(sum, Reading::Unavailable(Reason::Disabled));
        assert!(requested <= live * 25);
    }
}

#[test]
fn live_slot_uses_slab_occupancy_and_rolls_back_page_callback_failures() {
    let pages = Single::default();
    let mut slab = Slab::try_indexed_in(&pages, compact(64), Inline::<1>::new())
        .expect("single-page directory");
    let endpoint: &dyn Release = &slab;
    let old = request(17);
    let goal = old.with_ceiling(31).expect("bounded request");
    let mut slot = LiveSlot::new();
    let backend = AllocError::backend(BackendDomain::posix_errno(), 12);
    pages.failure.set(Some(backend));
    assert_eq!(slot.try_allocate_with(endpoint, goal), Err(backend));
    assert!(slot.is_empty());
    pages
        .before_acquire
        .set(Some(|| panic!("precommit page callback")));
    assert!(catch_unwind(AssertUnwindSafe(|| slot.try_allocate_with(endpoint, goal))).is_err());
    assert!(slot.is_empty());
    assert_eq!(slab.page_count(), 0);
    assert_eq!(pages.returns.get(), 0);

    slot.try_allocate_with(endpoint, goal)
        .expect("reuse after failure");
    let record = slot.as_record().expect("live slot");
    let pointer = record.pointer();
    assert_eq!(record.request(), old);
    assert_eq!(record.granted_len(), 25);
    #[cfg(feature = "inspect-ext")]
    check_bytes(&slab, 1, 17);
    assert_eq!(
        slot.try_allocate_with(endpoint, request(33).exact()),
        Err(AllocError::corrupt_state())
    );
    assert_eq!(slot.as_record().expect("still live").pointer(), pointer);
    let mut other = LiveSlot::new();
    assert_eq!(
        other.try_allocate_with(endpoint, goal),
        Err(AllocError::metadata_exhausted())
    );
    assert!(other.is_empty());
    let new = aligned_request(24, 8);
    let retained = ResizeRange {
        source_offset: 23,
        destination_offset: 23,
        len: 1,
    };
    // SAFETY: This is the only occupied slot; byte 23 is within its grant
    // and is mapped to the same offset inside the new minimum.
    unsafe {
        pointer.add(23).write(13);
        let record = slot.as_record_mut().expect("still live");
        endpoint
            .try_resize(record, new.exact(), &[retained])
            .expect("same slab slot");
        assert_eq!(record.request(), new);
        assert_eq!(record.granted_len(), 24);
        assert_eq!(record.pointer(), pointer);
        assert_eq!(record.pointer().add(23).read(), 13);
        #[cfg(feature = "inspect-ext")]
        check_bytes(&slab, 1, 24);
        endpoint.release_from(&mut slot);
    }
    assert!(slot.is_empty());
    #[cfg(feature = "inspect-ext")]
    check_bytes(&slab, 0, 0);
    assert_eq!((pages.calls.get(), pages.returns.get()), (3, 0));
    assert_eq!(slab.try_trim(1), Ok(TrimReport::new(64, 1)));
    assert_eq!(pages.returns.get(), 1);
    assert!(!pages.mismatch.get());
}

#[test]
fn native_and_default_dyn_slots_keep_exact_requests_separate_from_authorization() {
    let mut slab = Slab::try_indexed_in(&Heap, compact(128), Inline::<1>::new())
        .expect("single-page directory");
    let minimum = request(17);
    let explicit = minimum.with_ceiling(31).expect("bounded request");
    let endpoint: &dyn Release = &slab;
    let fallback = ValueOnly(endpoint);
    let adapted: &dyn Release = &fallback;
    let forwarded: &dyn Release = &endpoint;
    let mut exact = LiveSlot::new();
    let mut granted = LiveSlot::new();

    for route in [endpoint, adapted, forwarded] {
        // SAFETY: Both slots are initially vacant and retired through the same view.
        unsafe {
            route
                .try_allocate_into(minimum, None, &mut exact)
                .expect("raw exact allocation");
            let (request, ceiling) = explicit.slot_args();
            route
                .try_allocate_into(request, ceiling, &mut granted)
                .expect("raw explicit allocation");
            let a = exact.as_record().expect("exact record");
            let b = granted.as_record().expect("authorized record");
            assert_eq!(a.request(), minimum);
            assert_eq!(b.request(), minimum);
            assert_ne!(a.pointer(), b.pointer());
            assert_eq!(a.granted_len(), 17);
            assert_eq!(b.granted_len(), 25);
            a.pointer().add(16).write(0x45);
            b.pointer().add(24).write(0x78);
            #[cfg(feature = "inspect-ext")]
            check_bytes(&slab, 2, 34);
            route.release_from(&mut granted);
            assert_eq!(a.pointer().add(16).read(), 0x45);
            route.release_from(&mut exact);
        }
        assert!(exact.is_empty());
        assert!(granted.is_empty());
        assert_eq!(
            granted.try_allocate_with(route, request(33).exact()),
            Err(AllocError::unsupported_layout())
        );
        assert!(granted.is_empty());
        #[cfg(feature = "inspect-ext")]
        check_bytes(&slab, 0, 0);
    }
    assert_eq!(slab.try_trim(1), Ok(TrimReport::new(128, 1)));
}

#[test]
fn dyn_quota_slot_forwarding_caps_grants_and_refunds_both_ledgers() {
    let mut slab = Slab::try_indexed_in(&Heap, compact(128), Inline::<1>::new())
        .expect("single-page directory");
    let minimum = request(17);
    let explicit = minimum.with_ceiling(31).expect("bounded request");
    let quota = Quota::with_access_limit(&slab, QuotaLimits::new(34, 2), 39);
    let endpoint: &dyn Release = &quota;
    let mut exact = LiveSlot::new();
    let mut granted = LiveSlot::new();
    let mut denied = LiveSlot::new();
    exact
        .try_allocate_with(endpoint, minimum.exact())
        .expect("default exact grant");
    granted
        .try_allocate_with(endpoint, explicit)
        .expect("capped grant");
    let a = exact.as_record().expect("exact record");
    let b = granted.as_record().expect("authorized record");
    let pointer = b.pointer();
    assert_eq!(a.granted_len(), 17);
    assert_eq!(b.granted_len(), 22);
    assert_eq!(b.request(), minimum);
    assert_eq!(quota.stats().live_requested_bytes(), 34);
    assert_eq!(quota.stats().live_accessible_bytes(), 39);
    assert_eq!(quota.stats().live_blocks(), 2);
    // SAFETY: Byte 21 is inside this unique capped grant.
    unsafe { pointer.add(21).write(0x94) };
    assert_eq!(
        denied.try_allocate_with(endpoint, minimum.exact()),
        Err(AllocError::quota_exceeded())
    );
    assert!(denied.is_empty());
    assert_eq!(granted.as_record().expect("still live").pointer(), pointer);
    assert_eq!(quota.stats().live_requested_bytes(), 34);
    assert_eq!(quota.stats().live_accessible_bytes(), 39);
    assert_eq!(slab.page_count(), 1);
    #[cfg(feature = "inspect-ext")]
    check_bytes(&slab, 2, 34);

    // SAFETY: The two unique records are retired through the issuing quota.
    unsafe {
        assert_eq!(pointer.add(21).read(), 0x94);
        endpoint.release_from(&mut granted);
        assert_eq!(quota.stats().live_requested_bytes(), 17);
        assert_eq!(quota.stats().live_accessible_bytes(), 17);
        assert_eq!(quota.stats().live_blocks(), 1);
        endpoint.release_from(&mut exact);
    }
    assert!(exact.is_empty());
    assert!(granted.is_empty());
    assert_eq!(quota.stats().live_requested_bytes(), 0);
    assert_eq!(quota.stats().live_accessible_bytes(), 0);
    assert_eq!(quota.stats().live_blocks(), 0);
    #[cfg(feature = "inspect-ext")]
    check_bytes(&slab, 0, 0);
    assert_eq!(slab.try_trim(1), Ok(TrimReport::new(128, 1)));
    assert_eq!(slab.page_count(), 0);
}

#[test]
fn same_slot_uses_the_exact_new_request_and_never_acquires_a_page() {
    let pages = Single::default();
    let mut slab = Slab::try_indexed_in(&pages, compact(64), Inline::<2>::new())
        .expect("directory with spare capacity");
    let small = request(17);
    let old = small;
    let mut p = slab.try_allocate(old.exact()).expect("first page");
    let addr = p.pointer().addr();
    #[cfg(feature = "inspect-ext")]
    check_bytes(&slab, 1, 17);
    let range = ResizeRange {
        source_offset: 0,
        destination_offset: 0,
        len: 17,
    };
    // SAFETY: The same 17 initialized bytes survive each new exact request.
    // No other reference exists and all rejections retain the current owner.
    unsafe {
        p.pointer().write_bytes(93, 17);
        for new in [
            aligned_request(24, 8),
            request(25),
            aligned_request(25, 8),
            small,
        ] {
            slab.try_resize(&mut p, new.exact(), from_ref(&range))
                .expect("same-slot resize");
            assert_eq!(p.request(), new);
            assert_eq!(p.pointer().addr(), addr);
            assert_eq!(p.pointer().add(16).read(), 93);
            for bad in [request(26), aligned_request(17, 16)] {
                assert_eq!(
                    slab.try_resize(&mut p, bad.exact(), from_ref(&range)),
                    Err(AllocError::unsupported_layout())
                );
            }
            #[cfg(feature = "inspect-ext")]
            check_bytes(&slab, 1, new.layout().size());
            assert_eq!(pages.calls.get(), 1);
        }
        let new = aligned_request(25, 8);
        slab.try_resize(&mut p, new.exact(), &[])
            .expect("discarded contents");
        assert_eq!(p.pointer().addr(), addr);
        p.pointer().write_bytes(11, 25);
        slab.release(p);
    }
    #[cfg(feature = "inspect-ext")]
    check_bytes(&slab, 0, 0);
    assert_eq!(slab.try_trim(1), Ok(TrimReport::new(64, 1)));
    assert_eq!((pages.calls.get(), pages.returns.get()), (1, 1));
    assert!(!pages.mismatch.get());
}

#[test]
fn resize_of_a_narrow_slot_keeps_neighbor_borrow_and_total_requests() {
    let mut slab = Slab::try_new_in(Heap, compact(128)).expect("shared page");
    let old = request(17);
    let new = aligned_request(25, 8);
    let left = slab.try_allocate(old.exact()).expect("first slot");
    let mut right = slab.try_allocate(old.exact()).expect("next slot");
    assert_eq!(
        right.pointer().addr().get(),
        left.pointer().addr().get() + 32
    );
    let keep = [
        ResizeRange {
            source_offset: 1,
            destination_offset: 1,
            len: 2,
        },
        ResizeRange {
            source_offset: 16,
            destination_offset: 16,
            len: 1,
        },
        ResizeRange {
            source_offset: 17,
            destination_offset: 25,
            len: 0,
        },
    ];
    // SAFETY: The neighbor borrow is disjoint from the old/new right slot.
    // Only the original 17 bytes are reborrowed, but the returned pointer
    // must also permit writes to the newly granted tail.
    unsafe {
        left.pointer().write(5);
        let neighbor = left.pointer().as_ref();
        right.pointer().write_bytes(6, 17);
        let narrow = NonNull::from(&mut *right.pointer().cast::<[u8; 17]>().as_ptr()).cast();
        slab.try_resize(&mut right, new.exact(), &keep)
            .expect("grow right slot");
        assert_eq!(right.pointer(), narrow);
        let p = right;
        p.pointer().add(17).write_bytes(7, 8);
        assert_eq!(
            (p.pointer().add(2).read(), p.pointer().add(16).read()),
            (6, 6)
        );
        assert_eq!(p.pointer().add(24).read(), 7);
        #[cfg(feature = "inspect-ext")]
        check_bytes(&slab, 2, 42);
        slab.release(p);
        #[cfg(feature = "inspect-ext")]
        check_bytes(&slab, 1, 17);
        assert_eq!(*neighbor, 5);
        slab.release(left);
    }
    #[cfg(feature = "inspect-ext")]
    check_bytes(&slab, 0, 0);
    assert_eq!(slab.try_trim(1), Ok(TrimReport::new(128, 1)));
}

#[test]
fn resize_reads_the_matching_leaf_without_touching_summary_or_queues() {
    let mut slab = Slab::try_indexed_in(Heap, compact(8192), Inline::<1>::new())
        .expect("one page with summaries");
    let n = slab.slot_capacity_per_page();
    assert!(n > 2 * usize::BITS as usize);
    let old = request(17);
    let new = request(25);
    let mut slots: Vec<_> = (0..n)
        .map(|_| slab.try_allocate(old.exact()).expect("fill"))
        .collect();
    let mut last = slots.pop().expect("last slot");
    let first = slots.remove(0);
    let hole_addr = first.pointer();
    // SAFETY: Each entry has exclusive ownership. The last bit is in a
    // different leaf from the freed first slot; no payload is initialized.
    unsafe {
        slab.release(first);
        #[cfg(feature = "diagnostics")]
        let before = slab.diagnostics();
        let before_addr = last.pointer();
        slab.try_resize(&mut last, new.exact(), &[])
            .expect("last live slot");
        assert_eq!(last.pointer(), before_addr);
        let p = last;
        #[cfg(feature = "diagnostics")]
        assert_eq!(slab.diagnostics(), before);
        #[cfg(feature = "inspect-ext")]
        check_bytes(&slab, n - 1, (n - 2) * 17 + 25);
        let hole = slab
            .try_allocate(old.exact())
            .expect("first hole is still available");
        assert_eq!(hole.pointer(), hole_addr);
        assert_eq!(
            slab.try_allocate(old.exact()).err(),
            Some(AllocError::metadata_exhausted())
        );
        slab.release(p);
        for slot in slots.into_iter().chain([hole]) {
            slab.release(slot);
        }
    }
    assert_eq!(slab.try_trim(1), Ok(TrimReport::new(8192, 1)));
}

#[test]
fn same_layout_swap_must_honor_failure_and_disjoint_replacement() {
    let pages = Single::default();
    let slot = request(17);
    let swap = [
        ResizeRange {
            source_offset: 0,
            destination_offset: 16,
            len: 1,
        },
        ResizeRange {
            source_offset: 16,
            destination_offset: 0,
            len: 1,
        },
    ];
    let mut slab = Slab::try_new_in(&pages, compact(64)).expect("limited provider");
    let mut p = slab.try_allocate(slot.exact()).expect("first page");
    let backend = AllocError::backend(BackendDomain::posix_errno(), 12);
    pages.failure.set(Some(backend));
    // SAFETY: Initialize the two disjoint values before the swap attempt.
    // Refusal leaves this owner and its byte positions unchanged.
    unsafe {
        p.pointer().write(1);
        p.pointer().add(16).write(2);
        assert_eq!(slab.try_resize(&mut p, slot.exact(), &swap), Err(backend));
        assert_eq!(pages.calls.get(), 2);
        assert_eq!((p.pointer().read(), p.pointer().add(16).read()), (1, 2));
        #[cfg(feature = "inspect-ext")]
        check_bytes(&slab, 1, 17);
        slab.release(p);
    }
    assert_eq!(slab.try_trim(1), Ok(TrimReport::new(64, 1)));
    let slab = Slab::try_new_in(Heap, compact(128)).expect("page with spare slot");
    let mut p = slab.try_allocate(slot.exact()).expect("first slot");
    // SAFETY: Both bytes are live and mapped to the opposite offsets.
    unsafe {
        p.pointer().write(1);
        p.pointer().add(16).write(2);
        let before = p.pointer();
        slab.try_resize(&mut p, slot.exact(), &swap)
            .expect("swap via second slot");
        assert_ne!(p.pointer(), before);
        let q = p;
        assert_eq!((q.pointer().read(), q.pointer().add(16).read()), (2, 1));
        slab.release(q);
    }
}

#[test]
fn resize_failure_then_preserved_ranges_on_another_page() {
    let slab = Slab::try_new_in(Heap, single()).expect("single slot pages");
    let old = request(12);
    let mut p = slab.try_allocate(old.exact()).expect("slot");
    let ranges = [
        ResizeRange {
            source_offset: 0,
            destination_offset: 6,
            len: 1,
        },
        ResizeRange {
            source_offset: 3,
            destination_offset: 2,
            len: 1,
        },
    ];
    // SAFETY: Only these initialized bytes survive, in disjoint target ranges.
    unsafe {
        p.pointer().write(12);
        p.pointer().add(3).write(31);
        assert_eq!(
            slab.try_resize(&mut p, request(81).exact(), &ranges),
            Err(AllocError::unsupported_layout())
        );
        assert_eq!(p.pointer().read(), 12);
        assert_eq!(p.pointer().add(3).read(), 31);
        let new = request(24);
        slab.try_resize(&mut p, new.exact(), &ranges)
            .expect("grows");
        let next = p;
        assert_eq!(next.pointer().add(6).read(), 12);
        assert_eq!(next.pointer().add(2).read(), 31);
        slab.release(next);
    }
}

#[cfg(feature = "window")]
#[repr(align(128))]
struct WindowData([MaybeUninit<u8>; 2560]);

#[cfg(feature = "window")]
#[test]
fn borrowed_window_uses_position_not_lease_count_and_returns_long_tail() {
    let mut bytes = WindowData([MaybeUninit::uninit(); 2560]);
    let start = bytes.0.as_ptr().addr();
    let source = BufferSource::new(&mut bytes.0[2048..]);
    let mut table = Bytes([MaybeUninit::uninit(); 2048]);
    let p = WindowPlan::try_new(start, single(), 17).expect("last position valid");
    let n = p.directory_layout().size();
    assert!(
        n < IndexedPlan::try_new(single(), 17)
            .expect("indexed")
            .directory_layout()
            .size()
    );
    let mut slab = WindowSlab::try_in_window(
        source,
        start,
        single(),
        Borrowed::new(17, &mut table.0[..n]),
    )
    .expect("window");
    let r = request(32);
    for _ in 0..2 {
        let mut ptr = slab.try_allocate(r.exact()).expect("last addressable base");
        assert_eq!(slab.metadata_usage().retained_bytes, 512);
        assert_eq!(slab.metadata_usage().limit, 17);
        assert_eq!(slab.page_count(), 1);
        assert_eq!(
            slab.try_allocate(r.exact()).err(),
            Some(AllocError::exhausted())
        );
        let new = aligned_request(80, 16);
        // SAFETY: Sole slot in the last sparse position, no surviving values.
        unsafe {
            let before = ptr.pointer();
            slab.try_resize(&mut ptr, new.exact(), &[])
                .expect("window slot");
            assert_eq!(ptr.pointer(), before);
            let mut p = ptr;
            p.pointer().add(79).write(13);
            assert_eq!(
                slab.try_resize(&mut p, request(81).exact(), &[]),
                Err(AllocError::unsupported_layout())
            );
            assert_eq!(p.pointer().add(79).read(), 13);
            slab.release(p);
        }
        assert_eq!(slab.try_trim(1), Ok(TrimReport::new(512, 1)));
    }
    let CloseOutcome::Released((source, m)) = slab.try_into_parts() else {
        panic!("released")
    };
    assert!(!source.is_leased());
    assert_eq!(m.into_buffer().len(), n);
}

#[cfg(feature = "window")]
#[test]
fn allocated_window_checks_endpoints_before_touching_any_page() {
    let mut bytes = WindowData([MaybeUninit::new(0xAC); 2560]);
    let start = bytes.0.as_ptr().addr();
    let metadata = Single::default();
    for addr in [start + 1, usize::MAX - 127] {
        let source = BufferSource::new(&mut bytes.0[128..]);
        // SAFETY: Stack-backed leases and a unique heap table are disjoint.
        let error = unsafe {
            WindowSlab::try_window_allocated_in(
                source,
                addr,
                single(),
                Allocated::new(1, &metadata),
            )
        }
        .err()
        .expect("invalid window");
        assert_eq!(error.stage(), InitStage::Window);
        assert_eq!(metadata.calls.get(), 0);
    }
    for addr in [start, start + 256] {
        let source = BufferSource::new(&mut bytes.0[128..]);
        // SAFETY: Exclusive stack bytes cannot intersect the metadata heap block.
        let slab = unsafe {
            WindowSlab::try_window_allocated_in(
                source,
                addr,
                single(),
                Allocated::new(1, &metadata),
            )
        }
        .expect("valid window");
        assert_eq!(
            slab.try_allocate(request(1).exact()).err(),
            Some(AllocError::unsupported_layout())
        );
        assert_eq!(slab.page_count(), 0);
        let CloseOutcome::Released((source, _)) = slab.try_into_parts() else {
            panic!("empty")
        };
        assert!(!source.is_leased());
        // SAFETY: An out-of-window page is returned before writing its prefix.
        assert!(bytes.0.iter().all(|b| unsafe { b.assume_init() } == 0xAC));
    }
    let source = BufferSource::new(&mut bytes.0[128..]);
    // SAFETY: Stack and heap leases are independent as above.
    let slab = unsafe {
        WindowSlab::try_window_allocated_in(
            source,
            start + 128,
            single(),
            Allocated::new(1, &metadata),
        )
    }
    .expect("valid window");
    let r = request(1);
    let slot = slab.try_allocate(r.exact()).expect("first position");
    assert_eq!(
        slab.try_allocate(r.exact()).err(),
        Some(AllocError::metadata_exhausted())
    );
    // SAFETY: The unique slot has no surviving accesses.
    unsafe { slab.release(slot) };
    let CloseOutcome::Released((source, _)) = slab.try_into_parts() else {
        panic!("released")
    };
    assert!(!source.is_leased());
    assert_eq!(metadata.returns.get(), 3);
    assert_eq!(metadata.calls.get(), 3);
    assert!(!metadata.mismatch.get());
}

#[cfg(feature = "window")]
#[test]
fn window_inline_slope_includes_only_owners_and_links() {
    let small = WindowSlab::<BufferSource<'_>, Inline<16>>::metadata_layout().size();
    let large = WindowSlab::<BufferSource<'_>, Inline<1024>>::metadata_layout().size();
    let plan = |n| {
        WindowPlan::try_new(0, single(), n)
            .expect("plan")
            .directory_layout()
            .size()
    };
    assert_eq!(large - small, plan(1024) - plan(16));
    assert_eq!(
        large - small,
        (1024 - 16) * (size_of::<Option<Extent>>() + 9)
    );
    if usize::BITS == 64 {
        assert_eq!((plan(16), plan(1024)), (528, 33792));
    }
}

#[test]
fn metered_directory_and_page_have_separate_release_boundaries() {
    let plan = IndexedPlan::try_new(single(), 1).expect("directory");
    let table = plan.directory_layout().size();
    let prefix = plan.page_layout().data_offset();
    for limits in [
        (127, table + prefix),
        (128, table + prefix - 1),
        (128, table + prefix),
    ] {
        let pages = Single::default();
        let book = Book::<2>::new(
            BudgetLimits::unlimited()
                .with_retained(limits.0)
                .with_metadata(limits.1),
        );
        let supply = BudgetedPages::new(&pages, book.bind::<Page>().expect("page slot"));
        let directory = BudgetedDirectory::new(
            Inline::<1>::new(),
            book.bind::<Metadata>().expect("directory slot"),
        );
        let mut slab = Slab::try_indexed_in(supply, single(), directory).expect("valid binding");
        assert_eq!(book.snapshot().metadata().held, table);
        let r = request(80);
        if limits.0 < 128 || limits.1 < table + prefix {
            assert_eq!(
                slab.try_allocate(r.exact()).err(),
                Some(AllocError::quota_exceeded())
            );
            assert_eq!(pages.calls.get(), 0);
            assert_eq!(book.snapshot().retained().peak_charged, 0);
            assert_eq!(book.snapshot().metadata().peak_charged, table);
        } else {
            pages.failure.set(Some(AllocError::exhausted()));
            assert_eq!(
                slab.try_allocate(r.exact()).err(),
                Some(AllocError::exhausted())
            );
            assert_eq!(book.snapshot().metadata().charged, table);
            assert_eq!(book.snapshot().retained().charged, 0);
            let p = slab.try_allocate(r.exact()).expect("space available");
            assert_eq!(
                slab.try_allocate(r.exact()).err(),
                Some(AllocError::metadata_exhausted())
            );
            assert_eq!(book.snapshot().metadata().held, table + prefix);
            // SAFETY: The sole live slot is paired with its issued request.
            unsafe { slab.release(p) };
            assert_eq!(book.snapshot().retained().held, 128);
            assert_eq!(book.snapshot().metadata().held, table + prefix);
            book.stop_admission();
            assert_eq!(slab.try_trim(1), Ok(TrimReport::new(128, 1)));
            assert_eq!(pages.returns.get(), 1);
            assert!(!pages.mismatch.get());
            assert_eq!(book.snapshot().retained().held, 0);
            assert_eq!(book.snapshot().metadata().held, table);
        }
        drop(slab);
        assert_eq!(book.snapshot().metadata().charged, 0);
        assert!(!book.snapshot().corrupt());
    }
}

#[test]
fn metered_directory_uses_the_lent_suffix_or_the_precise_independent_request() {
    let n = IndexedPlan::try_new(single(), 3)
        .expect("valid binding")
        .directory_layout()
        .size();
    let mut large = Bytes([MaybeUninit::uninit(); 2048]);
    let meta = Single::default();
    let book = Book::<1>::new(BudgetLimits::unlimited().with_metadata(n));
    let port = book.bind::<Metadata>().expect("directory slot");
    let short = BudgetedDirectory::new(Borrowed::new(3, &mut large.0[..n - 1]), &port);
    let invalid = Slab::try_indexed_in(Heap, single(), short)
        .err()
        .expect("short table");
    assert_eq!(invalid.alloc_error(), AllocError::metadata_exhausted());
    assert_eq!(book.snapshot().metadata().attempted, 0);
    let borrowed = BudgetedDirectory::new(Borrowed::new(3, &mut large.0[..n + 1]), &port);
    let error = Slab::try_indexed_in(Heap, single(), borrowed)
        .err()
        .expect("injected refusal");
    assert_eq!(error.alloc_error(), AllocError::quota_exceeded());
    assert_eq!(
        error.into_parts().1.into_parts().0.into_buffer().len(),
        n + 1
    );
    let policy = BudgetedDirectory::new(Allocated::new(3, &meta), &port);
    meta.failure.set(Some(AllocError::exhausted()));
    // SAFETY: The system test heap issues disjoint blocks for both domains.
    let error = unsafe { Slab::try_indexed_allocated_in(Heap, single(), policy) }
        .err()
        .expect("injected refusal");
    assert_eq!(error.alloc_error(), AllocError::exhausted());
    assert_eq!(book.snapshot().metadata().charged, 0);
    let (upstream, policy) = error.into_parts();
    // SAFETY: The returned domains are unchanged and still independent.
    let slab = unsafe { Slab::try_indexed_allocated_in(upstream, single(), policy) }
        .expect("valid binding");
    assert_eq!(book.snapshot().metadata().held, n);
    assert_eq!(meta.block.get().expect("table").1.layout().size(), n);
    let CloseOutcome::Released((_, _)) = slab.try_into_parts() else {
        panic!("idle")
    };
    assert_eq!(meta.returns.get(), 1);
    assert!(!meta.mismatch.get());
    assert_eq!(book.snapshot().metadata().charged, 0);
}

#[cfg(feature = "window")]
#[test]
fn metered_window_charges_whole_oversized_leases_and_returns_unpublished_pages() {
    let mut data = WindowData([MaybeUninit::uninit(); 2560]);
    let start = data.0.as_ptr().addr();
    let prefix = PageLayout::try_new(single())
        .expect("single page")
        .data_offset();
    let mut table = Bytes([MaybeUninit::uninit(); 2048]);
    let r = request(1);
    for (limit, index) in [(511, 16), (512, 15), (512, 16)] {
        let book = Book::<2>::new(BudgetLimits::unlimited().with_retained(limit));
        let source = BufferSource::new(&mut data.0[2048..]);
        let supply = BudgetedPages::new(source, book.bind::<Page>().expect("page slot"));
        let policy = BudgetedDirectory::new(
            Borrowed::new(index + 1, &mut table.0),
            book.bind::<Metadata>().expect("directory slot"),
        );
        let mut slab =
            WindowSlab::try_in_window(supply, start, single(), policy).expect("valid binding");
        assert_eq!(book.snapshot().metadata().held, 2048);
        if limit < 512 {
            assert_eq!(
                slab.try_allocate(r.exact()).err(),
                Some(AllocError::quota_exceeded())
            );
            assert_eq!(book.snapshot().retained().peak_held, 0);
        } else if index < 16 {
            assert_eq!(
                slab.try_allocate(r.exact()).err(),
                Some(AllocError::unsupported_layout())
            );
            assert_eq!(book.snapshot().retained().peak_held, 512);
        } else {
            let p = slab.try_allocate(r.exact()).expect("space available");
            assert_eq!(book.snapshot().retained().held, 512);
            assert_eq!(book.snapshot().metadata().held, 2048 + prefix);
            // SAFETY: Registered page's only slot, exact live request.
            unsafe { slab.release(p) };
            assert_eq!(slab.try_trim(1), Ok(TrimReport::new(512, 1)));
        }
        assert_eq!(book.snapshot().retained().charged, 0);
        assert_eq!(book.snapshot().metadata().charged, 2048);
        let CloseOutcome::Released((source, directory)) = slab.try_into_parts() else {
            panic!("idle")
        };
        assert!(!source.into_parts().0.is_leased());
        assert_eq!(directory.into_parts().0.into_buffer().len(), 2048);
        assert_eq!(book.snapshot().metadata().charged, 0);
    }
}
