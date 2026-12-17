use core::{alloc::Layout, cell::Cell, mem::MaybeUninit, ptr::NonNull};
use std::{
    alloc::{alloc, dealloc},
    rc::Rc,
};

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline};
use allocx_buffer::BufferSource;
use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, InspectOutput, LiveBlock, LiveSlot, Page,
    Release, Trim, TrimReport,
};
use allocx_quota::{Book, BudgetLimits};
use allocx_slab::{BudgetedPages, PageLayout, Slab, SlabOptions};
use allocx_sync::SpinLock;
use allocx_testkit::{AllocatorFactory, ConformanceOptions, ConformanceRunner};

#[repr(align(1024))]
struct AlignedStorage([MaybeUninit<u8>; 1024]);

struct Activity {
    last_allocation: Cell<Option<(usize, usize)>>,
    last_release: Cell<Option<(usize, usize)>>,
    releases: Cell<usize>,
}

impl Activity {
    fn new() -> Self {
        Self {
            last_allocation: Cell::new(None),
            last_release: Cell::new(None),
            releases: Cell::new(0),
        }
    }
}

struct TrackingAllocator<'a, A> {
    inner: A,
    activity: &'a Activity,
}

struct SystemPages;

struct SlabFactory;

fn request(size: usize, align: usize) -> AllocRequest {
    let layout = match Layout::from_size_align(size, align) {
        Ok(layout) => layout,
        Err(_) => panic!("test layout must be valid"),
    };
    match AllocRequest::try_new(layout) {
        Ok(request) => request,
        Err(_) => panic!("test request must be non-zero"),
    }
}

fn create_buddy(
    storage: &mut AlignedStorage,
    root_order: u32,
) -> Buddy<BufferSource<'_>, Inline<1, 16, 7>> {
    match Buddy::try_new_in(
        BufferSource::new(&mut storage.0),
        Geometry::try_new(
            BuddyOptions {
                root_order,
                min_order: 4,
            },
            1,
        )
        .expect("geometry"),
        Inline::<1, 16, 7>::new(),
    ) {
        Ok(buddy) => buddy,
        Err(_) => panic!("the caller buffer must fit"),
    }
}

fn create_slab<A: Release>(upstream: A, options: SlabOptions) -> Slab<A> {
    match Slab::try_new_in(upstream, options) {
        Ok(slab) => slab,
        Err(_) => panic!("the fixed class must fit its page"),
    }
}

fn allocate_slot<A: Allocate>(allocator: &A, request: AllocRequest) -> LiveBlock {
    match allocator.try_allocate(request.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("the slot must fit"),
    }
}

fn options() -> SlabOptions {
    SlabOptions {
        slot_size: 23,
        slot_align: 16,
        slab_size: 128,
    }
}

// SAFETY: Each successful call returns a disjoint block for the exact validated request layout.
unsafe impl Allocate for SystemPages {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        // SAFETY: AllocRequest always contains a valid non-zero Layout.
        let pointer = unsafe { alloc(*request.layout()) };
        let ptr = NonNull::new(pointer).ok_or(AllocError::exhausted())?;
        // SAFETY: A fresh, exclusive page of the requested layout.
        Ok(unsafe { LiveBlock::issue(ptr, goal, request.layout().size()) })
    }
}

// SAFETY: Every input pointer came from this allocation domain for its exact Layout.
unsafe impl Release for SystemPages {
    unsafe fn release(&self, block: LiveBlock) {
        let request = block.request();
        // SAFETY: The caller guarantees this exact live block belongs to SystemPages (C5–C6).
        unsafe { dealloc(block.pointer().as_ptr(), *request.layout()) };
    }
}

impl AllocatorFactory for SlabFactory {
    type Allocator = Slab<SystemPages>;

    fn create(&mut self) -> Result<Self::Allocator, AllocError> {
        Slab::try_new_in(
            SystemPages,
            SlabOptions {
                slot_size: 32,
                slot_align: 16,
                slab_size: 256,
            },
        )
        .map_err(|error| error.alloc_error())
    }

    fn supports(&self, layout: Layout) -> bool {
        layout.size() <= 32 && layout.align() <= 16
    }
}

// SAFETY: This fixture only records requests and forwards allocation to the same inner domain.
unsafe impl<A: Allocate> Allocate for TrackingAllocator<'_, A> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        self.activity
            .last_allocation
            .set(Some((request.layout().size(), request.layout().align())));
        self.inner.try_allocate(goal)
    }
}

// SAFETY: The fixture forwards the exact pointer/request pair to the allocator that created it.
unsafe impl<A: Release> Release for TrackingAllocator<'_, A> {
    unsafe fn release(&self, block: LiveBlock) {
        let request = block.request();
        self.activity
            .last_release
            .set(Some((request.layout().size(), request.layout().align())));
        self.activity.releases.set(self.activity.releases.get() + 1);
        // SAFETY: The wrapper preserves the original allocation domain and request (C5–C6).
        unsafe { self.inner.release(block) };
    }
}

#[test]
fn rejects_invalid_options_before_allocating_a_page() {
    let mut storage = AlignedStorage([const { MaybeUninit::uninit() }; 1024]);
    let activity = Activity::new();
    let upstream = TrackingAllocator {
        inner: create_buddy(&mut storage, 10),
        activity: &activity,
    };
    let error = match Slab::try_new_in(
        upstream,
        SlabOptions {
            slot_size: 16,
            slot_align: 3,
            slab_size: 128,
        },
    ) {
        Ok(_) => panic!("a non-power-of-two alignment must be rejected"),
        Err(error) => error,
    };
    assert_eq!(error.alloc_error(), AllocError::unsupported_layout());
    let upstream = error.into_upstream();
    assert_eq!(activity.last_allocation.get(), None);
    drop(upstream);
}

#[test]
fn allocates_across_pages_and_reuses_bitmap_slots_after_exhaustion() {
    let mut storage = AlignedStorage([const { MaybeUninit::uninit() }; 1024]);
    let activity = Activity::new();
    let upstream = TrackingAllocator {
        inner: create_buddy(&mut storage, 8),
        activity: &activity,
    };
    let mut slab = create_slab(upstream, options());
    assert_eq!(slab.slot_capacity_per_page(), 3);
    let allocation = request(13, 8);

    let first = allocate_slot(&slab, allocation);
    let second = allocate_slot(&slab, allocation);
    let third = allocate_slot(&slab, allocation);
    let fourth = allocate_slot(&slab, allocation);
    let fifth = allocate_slot(&slab, allocation);
    let sixth = allocate_slot(&slab, allocation);

    assert_eq!(slab.page_count(), 2);
    assert_eq!(activity.last_allocation.get(), Some((128, 128)));
    assert_eq!(first.pointer().as_ptr().align_offset(16), 0);
    assert_eq!(fourth.pointer().as_ptr().align_offset(16), 0);
    assert_eq!(
        second.pointer().as_ptr() as usize - first.pointer().as_ptr() as usize,
        32
    );
    assert_eq!(
        third.pointer().as_ptr() as usize - second.pointer().as_ptr() as usize,
        32
    );
    assert_eq!(
        fifth.pointer().as_ptr() as usize - fourth.pointer().as_ptr() as usize,
        32
    );
    assert_eq!(
        sixth.pointer().as_ptr() as usize - fifth.pointer().as_ptr() as usize,
        32
    );
    // SAFETY: All six pointers are unique live slots covering the requested byte range.
    unsafe {
        first.pointer().as_ptr().write_bytes(0x31, 13);
        second.pointer().as_ptr().write_bytes(0x32, 13);
        third.pointer().as_ptr().write_bytes(0x33, 13);
        fourth.pointer().as_ptr().write_bytes(0x34, 13);
        fifth.pointer().as_ptr().write_bytes(0x35, 13);
        sixth.pointer().as_ptr().write_bytes(0x36, 13);
    }
    assert_eq!(
        slab.try_allocate(allocation.exact()).err(),
        Some(AllocError::exhausted())
    );
    assert_eq!(
        slab.try_allocate(request(24, 16).exact()).err(),
        Some(AllocError::unsupported_layout())
    );
    assert_eq!(
        slab.try_allocate(request(8, 32).exact()).err(),
        Some(AllocError::unsupported_layout())
    );
    // SAFETY: These initialized slots remain live after the failed page acquisition.
    unsafe {
        assert_eq!(first.pointer().as_ptr().read(), 0x31);
        assert_eq!(second.pointer().as_ptr().read(), 0x32);
        assert_eq!(third.pointer().as_ptr().read(), 0x33);
        assert_eq!(fourth.pointer().as_ptr().read(), 0x34);
        assert_eq!(fifth.pointer().as_ptr().read(), 0x35);
        assert_eq!(sixth.pointer().as_ptr().read(), 0x36);
    }

    // SAFETY: `first` is the unique live slot allocated with `allocation` above.
    let before = first.pointer();
    unsafe { slab.release(first) };
    let reused = match slab.try_allocate(allocation.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("a released bitmap slot must be reusable"),
    };
    assert_eq!(reused.pointer(), before);

    // SAFETY: Each pointer below is a unique live slot paired with its original request.
    unsafe {
        slab.release(reused);
        slab.release(second);
        slab.release(third);
        slab.release(fourth);
        slab.release(fifth);
        slab.release(sixth);
    }
    let report = match slab.try_trim(1) {
        Ok(report) => report,
        Err(_) => panic!("empty pages must trim without failure"),
    };
    assert_eq!(report, TrimReport::new(128, 1));
    assert_eq!(slab.page_count(), 1);
    let report = match slab.try_trim(usize::MAX) {
        Ok(report) => report,
        Err(_) => panic!("remaining empty pages must trim"),
    };
    assert_eq!(report, TrimReport::new(128, 1));
    assert_eq!(slab.page_count(), 0);
    assert_eq!(activity.last_release.get(), Some((128, 128)));
    assert_eq!(activity.releases.get(), 2);
}

#[test]
fn trim_preserves_live_pages_and_zero_target_does_no_work() {
    let mut storage = AlignedStorage([const { MaybeUninit::uninit() }; 1024]);
    let activity = Activity::new();
    let upstream = TrackingAllocator {
        inner: create_buddy(&mut storage, 8),
        activity: &activity,
    };
    let mut slab = create_slab(upstream, options());
    let allocation = request(13, 8);
    let first = allocate_slot(&slab, allocation);
    let second = allocate_slot(&slab, allocation);
    let third = allocate_slot(&slab, allocation);
    let live = allocate_slot(&slab, allocation);
    // SAFETY: `live` is a unique live slot with at least the requested 13 writable bytes.
    unsafe { live.pointer().as_ptr().write_bytes(0xA5, 13) };

    assert_eq!(slab.try_trim(0), Ok(TrimReport::default()));
    assert_eq!(slab.page_count(), 2);
    // SAFETY: These are the first page's unique live slots and match their allocation request.
    unsafe {
        slab.release(first);
        slab.release(second);
        slab.release(third);
    }
    let report = match slab.try_trim(1) {
        Ok(report) => report,
        Err(_) => panic!("the empty page must be trimmable"),
    };
    assert_eq!(report, TrimReport::new(128, 1));
    assert_eq!(slab.page_count(), 1);
    // SAFETY: The live page remains allocated after trimming the other page.
    unsafe { assert_eq!(live.pointer().as_ptr().read(), 0xA5) };

    // SAFETY: `live` is still the unique live slot returned by this slab.
    unsafe { slab.release(live) };
    let report = match slab.try_trim(256) {
        Ok(report) => report,
        Err(_) => panic!("the final empty page must be trimmable"),
    };
    assert_eq!(report, TrimReport::new(128, 1));
    assert_eq!(slab.page_count(), 0);
    assert_eq!(activity.releases.get(), 2);
}

#[test]
fn drop_returns_empty_pages_but_keeps_pages_with_live_slots() {
    let mut storage = AlignedStorage([const { MaybeUninit::uninit() }; 1024]);
    let activity = Activity::new();
    let upstream = TrackingAllocator {
        inner: create_buddy(&mut storage, 10),
        activity: &activity,
    };
    let slab = create_slab(upstream, options());
    let allocation = request(13, 8);
    let live = allocate_slot(&slab, allocation);
    drop(slab);
    assert_eq!(activity.releases.get(), 0);
    let _ = live;

    let mut storage = AlignedStorage([const { MaybeUninit::uninit() }; 1024]);
    let activity = Activity::new();
    let upstream = TrackingAllocator {
        inner: create_buddy(&mut storage, 10),
        activity: &activity,
    };
    let slab = create_slab(upstream, options());
    let allocation = request(13, 8);
    let empty = allocate_slot(&slab, allocation);
    // SAFETY: `empty` is the unique live slot returned by this slab.
    unsafe { slab.release(empty) };
    drop(slab);
    assert_eq!(activity.releases.get(), 1);
    assert_eq!(activity.last_release.get(), Some((128, 128)));
}

#[test]
fn passes_allocx_testkit_allocation_and_release_conformance() {
    let options = ConformanceOptions {
        seed: 0x51AB,
        steps: 128,
        max_live_blocks: 12,
        max_request_size: 24,
        max_alignment: 16,
    };
    let mut runner = ConformanceRunner::new(SlabFactory, options);
    let report = runner.run();
    assert_eq!(report.cases_run, report.cases_passed);
    assert!(report.failures.is_empty());
    assert!(report.skipped_cases.is_empty());
}

#[test]
fn send_upstream_slabs_can_be_shared_through_the_outer_spinlock() {
    fn assert_send_sync<T: Send + Sync>() {}

    assert_send_sync::<SpinLock<Slab<SystemPages>>>();
}

#[test]
fn inspect_reports_page_retention_live_slots_and_page_counter() {
    let mut storage = AlignedStorage([const { MaybeUninit::uninit() }; 1024]);
    let slab = create_slab(create_buddy(&mut storage, 10), options());
    let _slot = allocate_slot(&slab, request(13, 8));
    let mut nodes = [None; 1];
    let mut counters = [None; 1];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    output.capture(&slab);
    let stats = output
        .nodes()
        .first()
        .and_then(Option::as_ref)
        .map(|node| node.stats());
    assert_eq!(stats.map(|stats| stats.live_blocks()), Some(Some(1)));
    assert_eq!(stats.map(|stats| stats.live_requested_bytes()), Some(None));
    assert_eq!(stats.map(|stats| stats.retained_bytes()), Some(Some(128)));
    assert_eq!(
        output
            .counters()
            .first()
            .and_then(Option::as_ref)
            .map(|counter| counter.name()),
        Some("allocx-slab::pages")
    );
    assert_eq!(
        output
            .counters()
            .first()
            .and_then(Option::as_ref)
            .map(|counter| counter.value()),
        Some(1)
    );
}

#[cfg(all(feature = "diagnostics", not(miri)))]
#[test]
fn indexed_free_work_is_bounded_by_key_width_at_all_occupancies() {
    use allocx_slab::Inline as SlabInline;
    use std::thread::Builder;

    // The largest case intentionally reserves a large inline metadata budget.
    Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            let mut slab = Slab::try_indexed_in(
                SystemPages,
                SlabOptions {
                    slot_size: 80,
                    slot_align: 16,
                    slab_size: 128,
                },
                SlabInline::<1024>::new(),
            )
            .expect("single slot pages");
            let layout = request(64, 16);
            let mut blocks = Vec::new();
            assert_eq!(slab.slot_capacity_per_page(), 1);
            for count in [1, 16, 256, 1024] {
                while blocks.len() < count {
                    blocks.push(slab.try_allocate(layout.exact()).expect("another page"));
                }
                for slot in [0, count - 1, count / 3] {
                    let before = slab.work();
                    // SAFETY: Only this slot is freed; the very same page is reused.
                    let before_addr = blocks[slot].pointer();
                    unsafe { slab.release(blocks.remove(slot)) };
                    let after = slab.work();
                    assert!((1..=1 + usize::BITS as usize - 7).contains(&(after.0 - before.0)));
                    assert_eq!(before.1, after.1);
                    let next = slab
                        .try_allocate(layout.exact())
                        .expect("reuse available page");
                    assert_eq!(next.pointer(), before_addr);
                    assert_eq!(slab.work().1 - after.1, 1);
                    blocks.insert(slot, next);
                }
            }
            assert_eq!(
                slab.try_allocate(layout.exact()).err(),
                Some(AllocError::metadata_exhausted())
            );
            for block in blocks {
                // SAFETY: One unique allocation per remaining page.
                unsafe { slab.release(block) };
            }
            assert_eq!(
                slab.try_trim(usize::MAX),
                Ok(TrimReport::new(128 * 1024, 1024))
            );
        })
        .expect("test thread")
        .join()
        .expect("page model");
}

struct Reentrant<'a> {
    callback: &'a Cell<Option<&'a dyn Fn()>>,
    returns: &'a Cell<usize>,
}

// SAFETY: Acquisitions use the system test allocator and never alias a live page.
unsafe impl Allocate for Reentrant<'_> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        if let Some(callback) = self.callback.take() {
            callback();
        }
        SystemPages.try_allocate(goal)
    }
}

// SAFETY: Every returned page belongs to the same system test domain.
unsafe impl Release for Reentrant<'_> {
    unsafe fn release(&self, block: LiveBlock) {
        self.returns.set(self.returns.get() + 1);
        if let Some(callback) = self.callback.take() {
            callback();
        }
        // SAFETY: The exact page owner and original request are preserved.
        unsafe { SystemPages.release(block) };
    }
}

#[test]
fn reentrant_free_during_acquisition_reuses_the_old_page() {
    let callback = Cell::new(None);
    let returns = Cell::new(0);
    let hook;
    let slab = Rc::new(
        Slab::try_new_in(
            Reentrant {
                callback: &callback,
                returns: &returns,
            },
            SlabOptions {
                slot_size: 80,
                slot_align: 16,
                slab_size: 128,
            },
        )
        .expect("single slot page"),
    );
    let r = request(80, 16);
    let endpoint: &dyn Release = slab.as_ref();
    let mut old = LiveSlot::new();
    old.try_allocate_with(endpoint, r.exact())
        .expect("one page");
    let before = old.as_record().expect("live record").pointer();
    let old = Cell::new(old);
    let weak = Rc::downgrade(&slab);
    hook = move || {
        let slab = weak.upgrade().expect("live domain");
        let endpoint: &dyn Release = slab.as_ref();
        let mut nested = LiveSlot::new();
        assert_eq!(
            nested.try_allocate_with(endpoint, r.exact()),
            Err(AllocError::would_block())
        );
        assert!(nested.is_empty());
        let mut old = old.take();
        // SAFETY: The hook owns this unique slot and runs just once. An
        // attempted same-slot renewal keeps all existing bytes stationary.
        unsafe {
            let record = old.as_record_mut().expect("occupied during acquire");
            assert_eq!(
                endpoint.try_resize(record, request(64, 16).exact(), &[]),
                Err(AllocError::would_block())
            );
            assert_eq!(record.request(), r);
            assert_eq!(record.pointer(), before);
            endpoint.release_from(&mut old);
        }
        assert!(old.is_empty());
        assert_eq!(
            nested.try_allocate_with(endpoint, r.exact()),
            Err(AllocError::would_block())
        );
        assert!(nested.is_empty());
    };
    callback.set(Some(&hook));
    let mut reused = LiveSlot::new();
    reused
        .try_allocate_with(endpoint, r.exact())
        .expect("reentrant free");
    assert_eq!(
        reused.as_record().expect("new generation").pointer(),
        before
    );
    assert_eq!(returns.get(), 1);
    assert_eq!(slab.page_count(), 1);
    // SAFETY: Only the latest owner is released, through the issuing domain.
    unsafe { endpoint.release_from(&mut reused) };
    assert!(reused.is_empty());
    drop(slab);
    assert_eq!(returns.get(), 2);
}

#[test]
fn recheck_lowest_hole_after_both_acquire_and_spare_return_callbacks() {
    use allocx_slab::Borrowed;

    let callback = Cell::new(None);
    let returns = Cell::new(0);
    let mut table = AlignedStorage([MaybeUninit::uninit(); 1024]);
    let on_return;
    let on_acquire;
    let slab = Rc::new(
        Slab::try_indexed_in(
            Reentrant {
                callback: &callback,
                returns: &returns,
            },
            SlabOptions {
                slot_size: 1,
                slot_align: 1,
                slab_size: if cfg!(miri) { 256 } else { 8192 },
            },
            Borrowed::new(2, &mut table.0),
        )
        .expect("two positions"),
    );
    let r = request(1, 1);
    let mut live = (0..slab.slot_capacity_per_page())
        .map(|_| slab.try_allocate(r.exact()).expect("one page"))
        .collect::<Vec<_>>();
    let last = live.pop().expect("last");
    let first = live.remove(0);
    let before_first = first.pointer();
    let before_last = last.pointer();
    let first = Cell::new(Some(first));
    let last = Cell::new(Some(last));
    let pending = Rc::new(Cell::new(Some(live.remove(0))));
    let during_return = pending.clone();
    let during_acquire = pending.clone();
    let weak = Rc::downgrade(&slab);
    on_return = move || {
        let slab = weak.upgrade().expect("live domain");
        assert_eq!(
            slab.try_allocate(r.exact()).err(),
            Some(AllocError::would_block())
        );
        // SAFETY: The middle slot is untouched and no values are live in it.
        // Only this callback consumes the one-shot first-slot owner.
        unsafe {
            let mut middle = during_return.take().expect("middle");
            assert_eq!(
                slab.try_resize(&mut middle, r.exact(), &[]),
                Err(AllocError::would_block())
            );
            during_return.set(Some(middle));
            slab.release(first.take().expect("one callback"));
        }
    };
    let weak = Rc::downgrade(&slab);
    let next = &callback;
    let hook = &on_return;
    on_acquire = move || {
        let slab = weak.upgrade().expect("live domain");
        assert_eq!(
            slab.try_allocate(r.exact()).err(),
            Some(AllocError::would_block())
        );
        // SAFETY: The distinct pending owner remains live across both callbacks;
        // only this callback releases the last slot.
        unsafe {
            let mut middle = during_acquire.take().expect("middle");
            assert_eq!(
                slab.try_resize(&mut middle, r.exact(), &[]),
                Err(AllocError::would_block())
            );
            during_acquire.set(Some(middle));
            slab.release(last.take().expect("one callback"));
        }
        next.set(Some(hook));
    };
    callback.set(Some(&on_acquire));
    let a = slab.try_allocate(r.exact()).expect("lowest of both holes");
    assert_eq!(returns.get(), 1);
    assert_eq!(a.pointer(), before_first);
    let b = slab.try_allocate(r.exact()).expect("late hole");
    assert_eq!(b.pointer(), before_last);
    assert_eq!(slab.page_count(), 1);
    for p in live
        .into_iter()
        .chain([a, b, pending.take().expect("untouched")])
    {
        // SAFETY: Untouched middle slots and the two new owners, once each.
        unsafe { slab.release(p) };
    }
    drop(slab);
    assert_eq!(returns.get(), 2);
}

#[cfg(feature = "diagnostics")]
#[test]
fn real_pages_bound_tail_search_and_propagation_and_preserve_payload() {
    use allocx_slab::Inline as Slots;
    let geometries: &[(usize, usize)] = if cfg!(miri) {
        &[(128, 1), (256, 1)]
    } else {
        &[
            (128, 1),
            (4096, 64),
            (4096, 16),
            (4096, 8),
            (4096, 1),
            (65536, 8),
            (65536, 1),
        ]
    };
    for &(size, stride) in geometries {
        let o = SlabOptions {
            slot_size: stride,
            slot_align: stride.min(16),
            slab_size: size,
        };
        let mut slab = Slab::try_indexed_in(SystemPages, o, Slots::<1>::new()).expect("one page");
        let r = request(stride, o.slot_align);
        let page = slab.metadata_usage().page;
        let h = page.summary_levels() as usize;
        let mut live = Vec::new();
        for i in 0..page.slots() {
            let p = slab.try_allocate(r.exact()).expect("next slot");
            assert_eq!(
                p.pointer().addr().get() % size,
                page.data_offset() + stride * i
            );
            // SAFETY: Initialize every byte of a unique live slot.
            unsafe { p.pointer().as_ptr().write_bytes(i as u8, stride) };
            live.push(Some(p));
        }
        assert_eq!(
            slab.try_allocate(r.exact()).err(),
            Some(AllocError::metadata_exhausted())
        );
        assert_eq!(slab.diagnostics().acquired, 1);
        assert_eq!(slab.diagnostics().initialized_words, page.bitmap_words());
        for i in [page.slots() - 1, page.slots() / 2, 0, page.slots() - 1] {
            let before = slab.diagnostics();
            // SAFETY: One unique full-page slot, immediately replaced.
            let old = live[i].take().expect("one slot");
            let before_addr = old.pointer();
            unsafe { slab.release(old) };
            let p = slab.try_allocate(r.exact()).expect("only hole");
            assert_eq!(p.pointer(), before_addr);
            // SAFETY: Reinitialize the new owner, independent of stale data.
            unsafe { p.pointer().as_ptr().write_bytes(i as u8, stride) };
            live[i] = Some(p);
            let after = slab.diagnostics();
            let direct = if h == 0 { i / usize::BITS as usize } else { 0 };
            assert_eq!(after.leaf_reads - before.leaf_reads, 1 + direct);
            assert_eq!(after.summary_reads - before.summary_reads, h);
            assert_eq!(after.update_reads - before.update_reads, 2 * h);
            assert_eq!(after.update_writes - before.update_writes, 2 * h);
            assert_eq!(after.max_propagation, h);
        }
        for (i, p) in live.into_iter().flatten().enumerate() {
            // SAFETY: All initialized payloads remain live before release.
            unsafe {
                assert_eq!(p.pointer().read(), i as u8);
                assert_eq!(p.pointer().add(stride - 1).read(), i as u8);
                slab.release(p);
            }
        }
        assert_eq!(slab.try_trim(1), Ok(TrimReport::new(size, 1)));
        assert_eq!(slab.diagnostics().returned, 1);
    }
}

#[test]
fn metered_reentry_keeps_both_charges_until_spare_return_completes() {
    let callback = Cell::new(None);
    let returns = Cell::new(0);
    let observed = Cell::new(None);
    let book = Book::<1>::new(BudgetLimits::unlimited().with_retained(256));
    let on_return = || {
        let state = book.snapshot();
        observed.set(Some((state.retained().held, state.metadata().held)));
    };
    let on_acquire;
    let upstream = Reentrant {
        callback: &callback,
        returns: &returns,
    };
    let pages = BudgetedPages::new(upstream, book.bind::<Page>().expect("page slot"));
    let options = SlabOptions {
        slot_size: 80,
        slot_align: 16,
        slab_size: 128,
    };
    let prefix = PageLayout::try_new(options)
        .expect("single page")
        .data_offset();
    let slab = Rc::new(Slab::try_new_in(pages, options).expect("valid binding"));
    let r = request(80, 16);
    let old = slab.try_allocate(r.exact()).expect("space available");
    let before = old.pointer();
    let old = Cell::new(Some(old));
    let weak = Rc::downgrade(&slab);
    let next = &callback;
    let hook = &on_return;
    let ledger = &book;
    on_acquire = move || {
        let state = ledger.snapshot();
        assert_eq!(state.retained().pending, 128);
        assert_eq!(state.metadata().pending, prefix);
        let s = weak.upgrade().expect("live engine");
        assert_eq!(
            s.try_allocate(r.exact()).err(),
            Some(AllocError::would_block())
        );
        // SAFETY: This callback received ownership of the first slot.
        unsafe { s.release(old.take().expect("one callback")) };
        next.set(Some(hook));
    };
    callback.set(Some(&on_acquire));
    let replacement = slab.try_allocate(r.exact()).expect("space available");
    assert_eq!(before, replacement.pointer());
    assert_eq!(observed.get(), Some((256, 2 * prefix)));
    assert_eq!(book.snapshot().retained().held, 128);
    assert_eq!(book.snapshot().metadata().held, prefix);
    // SAFETY: Only the newly issued owner of this slot can release it.
    unsafe { slab.release(replacement) };
    drop(slab);
    assert_eq!(returns.get(), 2);
    assert_eq!(book.snapshot().retained().charged, 0);
    assert_eq!(book.snapshot().metadata().charged, 0);
}

#[cfg(feature = "inspect-ext")]
#[test]
fn detail_distinguishes_waste_from_vacant_and_blocks_locked_scans() {
    use allocx_core::diagnostics::{DiagnosticRequest, Reading};
    use allocx_slab::diag::{EMPTY_PAGES, OCCUPANCY, WASTE};
    let mut memory = AlignedStorage([MaybeUninit::uninit(); 1024]);
    let slab = create_slab(create_buddy(&mut memory, 10), options());
    let req = request(13, 8);
    let mut p = Some(allocate_slot(&slab, req));
    let defs = [OCCUPANCY, EMPTY_PAGES, WASTE];
    for released in [false, true] {
        if released {
            // SAFETY: Original request paired once.
            unsafe { slab.release(p.take().expect("one release")) }
        }
        let mut nodes = [None];
        let mut d = [None; 8];
        let mut out = InspectOutput::with_diagnostics(
            &mut nodes,
            &mut [],
            &mut d,
            DiagnosticRequest::selected(&defs).with_scan_budget(16),
        )
        .expect("out");
        out.capture(&slab);
        let data = out.diagnostics();
        assert_eq!(data.len(), 8);
        assert_eq!(
            data[1].expect("first bin").value,
            Reading::Exact(released as usize)
        );
        assert_eq!(
            data[7].expect("empty").value,
            Reading::Exact(released as usize)
        );
        #[cfg(feature = "diagnostic-events")]
        assert_eq!(
            data[0].expect("waste").value,
            Reading::Exact(if released {
                0
            } else {
                PageLayout::try_new(options()).expect("layout").stride() - 13
            })
        );
        #[cfg(not(feature = "diagnostic-events"))]
        assert!(matches!(
            data[0].expect("bounds").value,
            Reading::Bounds { .. }
        ));
    }
    let mut nodes = [None; 2];
    let mut d = [None; 8];
    let mut out = InspectOutput::with_diagnostics(
        &mut nodes,
        &mut [],
        &mut d,
        DiagnosticRequest::selected(&defs).with_scan_budget(16),
    )
    .expect("out");
    out.capture(&SpinLock::new(slab));
    assert_eq!(out.diagnostic_report().expect("details").scan_denied, 2);
}
