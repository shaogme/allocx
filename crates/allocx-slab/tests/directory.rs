use core::{
    alloc::Layout,
    cell::Cell,
    mem::{MaybeUninit, size_of},
    ptr::NonNull,
    slice::from_ref,
};
use std::alloc::{alloc, dealloc};

use allocx_core::{
    AllocError, AllocRequest, Allocate, BackendDomain, Metadata, Page, Release, ResizeRange, Trim,
    TrimReport,
};
use allocx_index::Directory;
use allocx_quota::{Book, BudgetLimits};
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

#[derive(Default)]
struct Single {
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
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: The request guarantees a nonzero aligned layout.
        NonNull::new(unsafe { alloc(*request.layout()) }).ok_or(AllocError::exhausted())
    }
}

// SAFETY: Same heap and exact issuing request.
unsafe impl Release for Heap {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The unique block is paired with this exact request by C5.
        unsafe { dealloc(pointer.as_ptr(), *request.layout()) };
    }
}

// SAFETY: The fixture allows only one outstanding heap block per instance.
unsafe impl Allocate for Single {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.calls.set(self.calls.get() + 1);
        if let Some(error) = self.failure.take() {
            return Err(error);
        }
        if self.block.get().is_some() {
            return Err(AllocError::exhausted());
        }
        let ptr = Heap.try_allocate(request)?;
        self.block.set(Some((ptr, request)));
        Ok(ptr)
    }
}

// SAFETY: The exact original owner is forwarded without allocating or unwinding.
unsafe impl Release for Single {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        self.returns.set(self.returns.get() + 1);
        let block = self.block.take();
        if block != Some((pointer, request)) {
            self.mismatch.set(true);
        }
        if let Some((base, original)) = block {
            // SAFETY: An issued, still-owned block has just been detached.
            unsafe { Heap.release(base, original) };
        }
    }
}

#[test]
fn exact_layout_limits_and_small_direct_pages() {
    let options = single();
    assert_eq!(
        IndexedPlan::try_new(options, 0).err(),
        Some(AllocError::metadata_exhausted())
    );
    assert!(IndexedPlan::try_new(options, Directory::LIMIT + 1).is_err());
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
        let p = slab.try_allocate(r).expect("more than sixteen positions");
        // SAFETY: Distinct newly acquired slot.
        unsafe { p.write(i) };
        ptrs.push(p);
    }
    assert_eq!(slab.try_allocate(r), Err(AllocError::metadata_exhausted()));
    let first = ptrs.remove(0);
    // SAFETY: Return only the slot removed from the model.
    unsafe { slab.release(first, r) };
    let CloseOutcome::Busy(mut slab) = slab.try_into_parts() else {
        panic!("still live")
    };
    assert_eq!(slab.page_count(), 17);
    let same = slab.try_allocate(r).expect("reuse even at limit");
    assert_eq!(same, first);
    // SAFETY: Unique newly reacquired slot.
    unsafe { slab.release(same, r) };
    assert_eq!(slab.try_trim(1), Ok(TrimReport::new(128, 1)));
    for (i, ptr) in ptrs.into_iter().enumerate() {
        // SAFETY: No freed page in this list; each stored byte is still live.
        unsafe {
            assert_eq!(ptr.read(), i as u8 + 1);
            slab.release(ptr, r);
        }
    }
    assert_eq!(slab.try_trim(usize::MAX), Ok(TrimReport::new(2048, 16)));
    let new = slab.try_allocate(r).expect("directory still bound");
    // SAFETY: Only slot of the new page, exact request.
    unsafe { slab.release(new, r) };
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
    let backend = AllocError::backend(BackendDomain::POSIX_ERRNO, 12);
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
    assert_eq!(slab.try_allocate(r), Err(backend));
    assert_eq!(slab.page_count(), 0);
    for _ in 0..3 {
        let p = slab.try_allocate(r).expect("new page");
        assert_eq!(slab.try_allocate(r), Err(AllocError::metadata_exhausted()));
        let new = request(65);
        // SAFETY: There are no live values; commit the new request before release.
        unsafe {
            let q = slab.try_resize(p, r, new, &[]).expect("reuse slot");
            assert_eq!(q, p);
            slab.release(q, new);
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
    let pages = Single::default();
    let metadata = Single::default();
    // SAFETY: Separate heap blocks for metadata and data.
    let slab =
        unsafe { Slab::try_indexed_allocated_in(&pages, single(), Allocated::new(1, &metadata)) }
            .expect("bound");
    let _live = slab.try_allocate(request(2)).expect("one live block");
    drop(slab);
    assert_eq!(metadata.returns.get(), 1);
    assert!(!metadata.mismatch.get());
    assert_eq!(pages.returns.get(), 0);
    let (base, layout) = pages.block.get().expect("not returned");
    // SAFETY: The test fixture owns the recorded original heap block and
    // there will be no further accesses after the dropped engine.
    unsafe { pages.release(base, layout) };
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
fn same_slot_uses_the_exact_new_request_and_never_acquires_a_page() {
    let pages = Single::default();
    let mut slab = Slab::try_indexed_in(&pages, compact(64), Inline::<2>::new())
        .expect("directory with spare capacity");
    let small = request(17);
    let mut old = small;
    let mut p = slab.try_allocate(old).expect("first page");
    let addr = p.addr();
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
        p.write_bytes(93, 17);
        for new in [
            aligned_request(24, 8),
            request(25),
            aligned_request(25, 8),
            small,
        ] {
            p = slab
                .try_resize(p, old, new, from_ref(&range))
                .expect("same-slot resize");
            old = new;
            assert_eq!(p.addr(), addr);
            assert_eq!(p.add(16).read(), 93);
            for bad in [request(26), aligned_request(17, 16)] {
                assert_eq!(
                    slab.try_resize(p, old, bad, from_ref(&range)),
                    Err(AllocError::unsupported_layout())
                );
            }
            #[cfg(feature = "inspect-ext")]
            check_bytes(&slab, 1, old.layout().size());
            assert_eq!(pages.calls.get(), 1);
        }
        let new = aligned_request(25, 8);
        let p = slab
            .try_resize(p, old, new, &[])
            .expect("discarded contents");
        assert_eq!(p.addr(), addr);
        p.write_bytes(11, 25);
        slab.release(p, new);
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
    let left = slab.try_allocate(old).expect("first slot");
    let right = slab.try_allocate(old).expect("next slot");
    assert_eq!(right.addr().get(), left.addr().get() + 32);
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
        left.write(5);
        let neighbor = left.as_ref();
        right.write_bytes(6, 17);
        let narrow = NonNull::from(&mut *right.cast::<[u8; 17]>().as_ptr()).cast();
        let p = slab
            .try_resize(narrow, old, new, &keep)
            .expect("grow right slot");
        assert_eq!(p, right);
        p.add(17).write_bytes(7, 8);
        assert_eq!((p.add(2).read(), p.add(16).read()), (6, 6));
        assert_eq!(p.add(24).read(), 7);
        #[cfg(feature = "inspect-ext")]
        check_bytes(&slab, 2, 42);
        slab.release(p, new);
        #[cfg(feature = "inspect-ext")]
        check_bytes(&slab, 1, 17);
        assert_eq!(*neighbor, 5);
        slab.release(left, old);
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
        .map(|_| slab.try_allocate(old).expect("fill"))
        .collect();
    let last = slots.pop().expect("last slot");
    let first = slots.remove(0);
    // SAFETY: Each entry has exclusive ownership. The last bit is in a
    // different leaf from the freed first slot; no payload is initialized.
    unsafe {
        slab.release(first, old);
        #[cfg(feature = "diagnostics")]
        let before = slab.diagnostics();
        let p = slab
            .try_resize(last, old, new, &[])
            .expect("last live slot");
        assert_eq!(p, last);
        #[cfg(feature = "diagnostics")]
        assert_eq!(slab.diagnostics(), before);
        #[cfg(feature = "inspect-ext")]
        check_bytes(&slab, n - 1, (n - 2) * 17 + 25);
        let hole = slab
            .try_allocate(old)
            .expect("first hole is still available");
        assert_eq!(hole, first);
        assert_eq!(
            slab.try_allocate(old),
            Err(AllocError::metadata_exhausted())
        );
        slab.release(p, new);
        for slot in slots.into_iter().chain([hole]) {
            slab.release(slot, old);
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
    let p = slab.try_allocate(slot).expect("first page");
    let backend = AllocError::backend(BackendDomain::POSIX_ERRNO, 12);
    pages.failure.set(Some(backend));
    // SAFETY: Initialize the two disjoint values before the swap attempt.
    // Refusal leaves this owner and its byte positions unchanged.
    unsafe {
        p.write(1);
        p.add(16).write(2);
        assert_eq!(slab.try_resize(p, slot, slot, &swap), Err(backend));
        assert_eq!(pages.calls.get(), 2);
        assert_eq!((p.read(), p.add(16).read()), (1, 2));
        #[cfg(feature = "inspect-ext")]
        check_bytes(&slab, 1, 17);
        slab.release(p, slot);
    }
    assert_eq!(slab.try_trim(1), Ok(TrimReport::new(64, 1)));
    let slab = Slab::try_new_in(Heap, compact(128)).expect("page with spare slot");
    let p = slab.try_allocate(slot).expect("first slot");
    // SAFETY: Both bytes are live and mapped to the opposite offsets.
    unsafe {
        p.write(1);
        p.add(16).write(2);
        let q = slab
            .try_resize(p, slot, slot, &swap)
            .expect("swap via second slot");
        assert_ne!(q, p);
        assert_eq!((q.read(), q.add(16).read()), (2, 1));
        slab.release(q, slot);
    }
}

#[test]
fn resize_failure_then_preserved_ranges_on_another_page() {
    let slab = Slab::try_new_in(Heap, single()).expect("single slot pages");
    let old = request(12);
    let p = slab.try_allocate(old).expect("slot");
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
        p.write(12);
        p.add(3).write(31);
        assert_eq!(
            slab.try_resize(p, old, request(81), &ranges),
            Err(AllocError::unsupported_layout())
        );
        assert_eq!(p.read(), 12);
        assert_eq!(p.add(3).read(), 31);
        let new = request(24);
        let next = slab.try_resize(p, old, new, &ranges).expect("grows");
        assert_eq!(next.add(6).read(), 12);
        assert_eq!(next.add(2).read(), 31);
        slab.release(next, new);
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
        let ptr = slab.try_allocate(r).expect("last addressable base");
        assert_eq!(slab.metadata_usage().retained_bytes, 512);
        assert_eq!(slab.metadata_usage().limit, 17);
        assert_eq!(slab.page_count(), 1);
        assert_eq!(slab.try_allocate(r), Err(AllocError::exhausted()));
        let new = aligned_request(80, 16);
        // SAFETY: Sole slot in the last sparse position, no surviving values.
        unsafe {
            let p = slab.try_resize(ptr, r, new, &[]).expect("window slot");
            assert_eq!(p, ptr);
            p.add(79).write(13);
            assert_eq!(
                slab.try_resize(p, new, request(81), &[]),
                Err(AllocError::unsupported_layout())
            );
            assert_eq!(p.add(79).read(), 13);
            slab.release(p, new);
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
            slab.try_allocate(request(1)),
            Err(AllocError::unsupported_layout())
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
    let slot = slab.try_allocate(r).expect("first position");
    assert_eq!(slab.try_allocate(r), Err(AllocError::metadata_exhausted()));
    // SAFETY: The unique slot has no surviving accesses.
    unsafe { slab.release(slot, r) };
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
            assert_eq!(slab.try_allocate(r), Err(AllocError::quota_exceeded()));
            assert_eq!(pages.calls.get(), 0);
            assert_eq!(book.snapshot().retained().peak_charged, 0);
            assert_eq!(book.snapshot().metadata().peak_charged, table);
        } else {
            pages.failure.set(Some(AllocError::exhausted()));
            assert_eq!(slab.try_allocate(r), Err(AllocError::exhausted()));
            assert_eq!(book.snapshot().metadata().charged, table);
            assert_eq!(book.snapshot().retained().charged, 0);
            let p = slab.try_allocate(r).expect("space available");
            assert_eq!(slab.try_allocate(r), Err(AllocError::metadata_exhausted()));
            assert_eq!(book.snapshot().metadata().held, table + prefix);
            // SAFETY: The sole live slot is paired with its issued request.
            unsafe { slab.release(p, r) };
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
            assert_eq!(slab.try_allocate(r), Err(AllocError::quota_exceeded()));
            assert_eq!(book.snapshot().retained().peak_held, 0);
        } else if index < 16 {
            assert_eq!(slab.try_allocate(r), Err(AllocError::unsupported_layout()));
            assert_eq!(book.snapshot().retained().peak_held, 512);
        } else {
            let p = slab.try_allocate(r).expect("space available");
            assert_eq!(book.snapshot().retained().held, 512);
            assert_eq!(book.snapshot().metadata().held, 2048 + prefix);
            // SAFETY: Registered page's only slot, exact live request.
            unsafe { slab.release(p, r) };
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
