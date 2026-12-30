use std::{
    alloc::{AllocError as StdError, Allocator, GlobalAlloc, Layout, System},
    cell::{Cell, UnsafeCell},
    mem::MaybeUninit,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::{NonNull, null_mut},
    slice::from_raw_parts,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline4K};
use allocx_buffer::BufferSource;
use allocx_core::{
    AllocError, AllocErrorKind, AllocRequest, Allocate, Domain, Release, ResizeRange,
};
use allocx_interop::{FromAllocator, FromGlobalAlloc, LocalStdBridge, StdOps};
use allocx_quota::{Quota, QuotaLimits, QuotaStats};
use allocx_vec::Vec as AxVec;

const SLOTS: usize = 4;

#[repr(C, align(64))]
struct Chunk([MaybeUninit<u8>; 128]);

struct StandardStorage(UnsafeCell<[Chunk; SLOTS]>);

struct Surplus<'a> {
    storage: &'a StandardStorage,
    in_use: Cell<[bool; SLOTS]>,
    reject: Cell<bool>,
    last_allocation: Cell<Option<Layout>>,
    last_release: Cell<Option<Layout>>,
    calls: Cell<usize>,
    zeroed_calls: Cell<usize>,
    releases: Cell<usize>,
}

#[repr(C, align(4096))]
struct LegacyChunk([MaybeUninit<u8>; 4096]);

struct LegacyStorage {
    storage: UnsafeCell<[LegacyChunk; SLOTS]>,
    in_use: [AtomicBool; SLOTS],
    ordinary: AtomicUsize,
    zeroed: AtomicUsize,
}

struct RejectLegacy;

#[repr(align(4096))]
struct Page([MaybeUninit<u8>; 4096]);

#[repr(align(64))]
struct AlignedZst;

struct CountedZst;

struct Drops<'a>(&'a Cell<usize>);

struct PanickingDrop;

thread_local! {
    static ZST_DROPS: Cell<usize> = const { Cell::new(0) };
}

static LEGACY: LegacyStorage = LegacyStorage::new();
static REJECT: RejectLegacy = RejectLegacy;
static ZERO_LEGACY: LegacyStorage = LegacyStorage::new();

impl StandardStorage {
    fn new() -> Self {
        Self(UnsafeCell::new(
            [const { Chunk([MaybeUninit::uninit(); 128]) }; SLOTS],
        ))
    }
}

impl<'a> Surplus<'a> {
    fn new(storage: &'a mut StandardStorage) -> Self {
        Self {
            storage,
            in_use: Cell::new([false; SLOTS]),
            reject: Cell::new(false),
            last_allocation: Cell::new(None),
            last_release: Cell::new(None),
            calls: Cell::new(0),
            zeroed_calls: Cell::new(0),
            releases: Cell::new(0),
        }
    }

    fn claim(&self, layout: Layout) -> Result<NonNull<[u8]>, StdError> {
        self.last_allocation.set(Some(layout));
        if self.reject.get() || layout.size() > 128 || layout.align() > 64 {
            return Err(StdError);
        }
        let mut used = self.in_use.get();
        let (index, slot) = used
            .iter_mut()
            .enumerate()
            .find(|(_, occupied)| !**occupied)
            .ok_or(StdError)?;
        // SAFETY: index is within the exclusive, stable backing array. Raw
        // derivation does not borrow other live regions as references.
        let ptr = unsafe { self.storage.0.get().cast::<Chunk>().add(index) };
        let block = NonNull::new(ptr.cast()).ok_or(StdError)?;
        *slot = true;
        self.in_use.set(used);
        Ok(NonNull::slice_from_raw_parts(block, 128))
    }
}

// SAFETY: Exclusive storage stays borrowed even if the allocator is moved.
// Each slot is disjoint and kept occupied until valid retirement. A fitting
// layout does not change the address-based identification of the owned slot.
unsafe impl Allocator for Surplus<'_> {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, StdError> {
        self.calls.set(self.calls.get().saturating_add(1));
        self.claim(layout)
    }

    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, StdError> {
        self.zeroed_calls
            .set(self.zeroed_calls.get().saturating_add(1));
        let memory = self.claim(layout)?;
        // SAFETY: The entire claimed slice, including excess, is now private.
        unsafe { memory.cast::<u8>().as_ptr().write_bytes(0, memory.len()) };
        Ok(memory)
    }

    unsafe fn deallocate(&self, pointer: NonNull<u8>, layout: Layout) {
        self.releases.set(self.releases.get().saturating_add(1));
        self.last_release.set(Some(layout));
        let mut used = self.in_use.get();
        for (index, slot) in used.iter_mut().enumerate() {
            // SAFETY: Enumerated over the exact number of backing slots.
            let base = unsafe { self.storage.0.get().cast::<Chunk>().add(index) };
            if pointer.as_ptr() == base.cast() {
                *slot = false;
                self.in_use.set(used);
                return;
            }
        }
    }
}

impl LegacyStorage {
    const fn new() -> Self {
        Self {
            storage: UnsafeCell::new([const { LegacyChunk([MaybeUninit::uninit(); 4096]) }; SLOTS]),
            in_use: [const { AtomicBool::new(false) }; SLOTS],
            ordinary: AtomicUsize::new(0),
            zeroed: AtomicUsize::new(0),
        }
    }

    fn claim(&self, layout: Layout) -> *mut u8 {
        if layout.size() > 4096 || layout.align() > 4096 {
            return null_mut();
        }
        for (index, slot) in self.in_use.iter().enumerate() {
            if slot
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                // SAFETY: The index is within the fixed backing and now exclusive.
                return unsafe { self.storage.get().cast::<LegacyChunk>().add(index).cast() };
            }
        }
        null_mut()
    }
}

// SAFETY: Each slot is handed out through an exclusive atomic claim and
// retirement publishes availability. Calls never touch allocated payloads.
unsafe impl Sync for LegacyStorage {}

// SAFETY: The static backing covers all supported layouts. The original
// base identifies a unique slot claimed until valid retirement.
unsafe impl GlobalAlloc for LegacyStorage {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.ordinary.fetch_add(1, Ordering::Relaxed);
        self.claim(layout)
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        self.zeroed.fetch_add(1, Ordering::Relaxed);
        let pointer = self.claim(layout);
        if !pointer.is_null() {
            // SAFETY: Exactly this nonzero layout is private until deallocation.
            unsafe { pointer.write_bytes(0, layout.size()) };
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, _: Layout) {
        for (index, slot) in self.in_use.iter().enumerate() {
            // SAFETY: The index is within the fixed backing; compare raw bases.
            let base = unsafe { self.storage.get().cast::<LegacyChunk>().add(index) };
            if base.cast::<u8>() == pointer {
                slot.store(false, Ordering::Release);
                return;
            }
        }
    }
}

// SAFETY: No operation returns an allocation or unwinds.
unsafe impl GlobalAlloc for RejectLegacy {
    unsafe fn alloc(&self, _: Layout) -> *mut u8 {
        null_mut()
    }

    unsafe fn dealloc(&self, _: *mut u8, _: Layout) {}
}

impl Drop for CountedZst {
    fn drop(&mut self) {
        ZST_DROPS.with(|n| n.set(n.get() + 1));
    }
}

impl Drop for Drops<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

impl Drop for PanickingDrop {
    fn drop(&mut self) {
        panic!("test element destructor");
    }
}

fn layout(size: usize, align: usize) -> Layout {
    Layout::from_size_align(size, align).expect("test layout")
}

fn request(size: usize, align: usize) -> AllocRequest {
    AllocRequest::try_new(layout(size, align)).expect("test nonzero layout")
}

fn check_declined(e: AllocError) {
    assert_eq!(e.kind(), AllocErrorKind::Backend);
    let code = e.final_cause().backend().expect("opaque refusal");
    assert_eq!(code.domain(), FromGlobalAlloc::<System>::backend_domain());
    assert_eq!(code.code(), 1);
}

#[test]
fn std_import_clamps_external_zeroed_slice_and_retires_exact() {
    let mut storage = StandardStorage::new();
    let standard = Surplus::new(&mut storage);
    let erased: &dyn Allocator = &standard;
    // SAFETY: The test allocator retires preallocated storage and only writes Cells.
    let ax = unsafe { FromAllocator::with_release(erased) };
    let exact = ax.try_allocate(request(17, 8).exact()).expect("exact");
    let bounded = ax
        .try_allocate_zeroed(request(17, 8).with_ceiling(25).expect("ceiling"))
        .expect("bounded zeroed");
    assert_eq!((exact.granted_len(), bounded.granted_len()), (17, 25));
    assert_eq!((standard.calls.get(), standard.zeroed_calls.get()), (1, 1));
    assert_eq!(standard.last_allocation.get(), Some(layout(17, 8)));
    // SAFETY: Only the confirmed zeroed grant is read; both live records
    // and the original exact layout are returned to their issuing adapter.
    unsafe {
        assert_eq!(from_raw_parts(bounded.pointer().as_ptr(), 25), &[0; 25]);
        ax.release(exact);
        ax.release(bounded);
    }
    assert_eq!(standard.last_release.get(), Some(layout(17, 8)));
    let max = ax
        .try_allocate(request(17, 8).with_ceiling(256).expect("ceiling"))
        .expect("externally bounded");
    assert_eq!(max.granted_len(), 128);
    // SAFETY: Same current exclusive receipt; larger grant is not the layout.
    unsafe { ax.release(max) };
    standard.reject.set(true);
    check_declined(
        ax.try_allocate(request(17, 8).exact())
            .expect_err("refusal"),
    );
    check_declined(
        ax.try_allocate_zeroed(request(17, 8).exact())
            .expect_err("zeroed refusal"),
    );
    assert_eq!((standard.calls.get(), standard.zeroed_calls.get()), (3, 2));
    assert_eq!(standard.in_use.get(), [false; SLOTS]);
    assert_eq!(standard.releases.get(), 3);
}

#[test]
fn legacy_zeroed_import_uses_only_the_configured_instance_and_exact_layout() {
    let instance: &dyn GlobalAlloc = &ZERO_LEGACY;
    // SAFETY: Static fixed slots, atomic-only retirement through this instance.
    let ax = unsafe { FromGlobalAlloc::with_release(instance) };
    let goal = request(17, 8).with_ceiling(32).expect("ceiling");
    let block = ax.try_allocate_zeroed(goal).expect("zeroed");
    assert_eq!(block.granted_len(), 17);
    assert_eq!(block.request(), goal.request());
    // SAFETY: The full grant was initialized; return its one live receipt.
    unsafe {
        assert_eq!(from_raw_parts(block.pointer().as_ptr(), 17), &[0; 17]);
        ax.release(block);
    }
    check_declined(
        ax.try_allocate_zeroed(request(4100, 8).exact())
            .expect_err("oversize"),
    );
    assert_eq!(ZERO_LEGACY.ordinary.load(Ordering::Relaxed), 0);
    assert_eq!(ZERO_LEGACY.zeroed.load(Ordering::Relaxed), 2);
    assert!(
        ZERO_LEGACY
            .in_use
            .iter()
            .all(|slot| !slot.load(Ordering::Relaxed))
    );
}

#[test]
fn imports_keep_copy_resize_and_original_request() {
    let mut storage = StandardStorage::new();
    let standard = Surplus::new(&mut storage);
    // SAFETY: Retirement only clears one slot of fixed storage and updates logs.
    let ax = unsafe { FromAllocator::with_release(&standard) };
    let mut block = ax
        .try_allocate(request(17, 8).with_ceiling(24).expect("grant"))
        .expect("block");
    // SAFETY: Both offsets lie inside the exclusive old grant.
    unsafe {
        block.pointer().as_ptr().add(2).write(11);
        block.pointer().as_ptr().add(23).write(42);
    };
    let mapping = [
        ResizeRange {
            source_offset: 23,
            destination_offset: 0,
            len: 1,
        },
        ResizeRange {
            source_offset: 2,
            destination_offset: 9,
            len: 1,
        },
    ];
    let next = request(19, 64).exact();
    let old_ptr = block.pointer();
    standard.reject.set(true);
    // SAFETY: All preserved values are described and no references are live.
    let e = unsafe { ax.try_resize(&mut block, next, &mapping) }.expect_err("copy refusal");
    check_declined(e);
    assert_eq!(block.pointer(), old_ptr);
    assert_eq!(block.request(), request(17, 8));
    assert_eq!(block.granted_len(), 24);
    // SAFETY: Refusal preserved the block and the initialized old byte.
    assert_eq!(unsafe { block.pointer().as_ptr().add(23).read() }, 42);
    standard.reject.set(false);
    // SAFETY: Same current exclusive record and valid simultaneous mapping.
    unsafe { ax.try_resize(&mut block, next, &mapping) }.expect("mapped replacement");
    assert_eq!(standard.last_release.get(), Some(layout(17, 8)));
    assert_eq!(block.request(), request(19, 64));
    assert!(block.pointer().addr().get().is_multiple_of(64));
    // SAFETY: The replacement initialized these two mapped bytes.
    unsafe {
        assert_eq!(block.pointer().as_ptr().read(), 42);
        assert_eq!(block.pointer().as_ptr().add(9).read(), 11);
        ax.release(block);
    }
    assert_eq!(standard.last_release.get(), Some(layout(19, 64)));
}

#[test]
fn legacy_direct_instance_and_real_allocx_vec() {
    let direct: &dyn GlobalAlloc = &LEGACY;
    // SAFETY: LegacyStorage returns its own statically provisioned slot with no allocation.
    let ax = unsafe { FromGlobalAlloc::with_release(direct) };
    let block = ax
        .try_allocate(request(1, 4096).with_ceiling(8192).expect("goal"))
        .expect("alignment");
    assert_eq!(block.granted_len(), 1);
    assert!(block.pointer().addr().get().is_multiple_of(4096));
    // SAFETY: Current receipt from the same adapter, with no outstanding references.
    unsafe { ax.release(block) };
    let mut v = AxVec::new_in(ax);
    for n in 0..47 {
        v.try_push(n).expect("push");
    }
    assert_eq!(v[46], 46);
    let refuse = FromGlobalAlloc::allocate_only(&REJECT);
    check_declined(
        refuse
            .try_allocate(request(1, 1).exact())
            .expect_err("null"),
    );
}

#[test]
fn bounded_fitting_is_not_a_quota_request() {
    let mut storage = StandardStorage::new();
    let standard = Surplus::new(&mut storage);
    // SAFETY: The fixed slot and Cell-only logs obey retirement rules.
    let inner = unsafe { FromAllocator::with_release(&standard) };
    let quota = Quota::with_access_limit(inner, QuotaLimits::new(22, 1), 24);
    let domain = Domain::new(&quota);
    // SAFETY: This local Quota and non-panicking inner path do not invoke
    // user callbacks. All calls keep the same private endpoint state.
    let ops = unsafe { StdOps::certify(domain.handle()) };
    let bridge = LocalStdBridge::<_, 1>::bounded(ops, 24);
    let view = bridge.allocator();
    let block = view.allocate_zeroed(layout(17, 8)).expect("zeroed");
    assert_eq!(block.len(), 24);
    // Quota uses the default hook on its own admission path, never bypassing it.
    assert_eq!((standard.calls.get(), standard.zeroed_calls.get()), (1, 0));
    let first = quota.stats();
    assert_eq!(first.live_requested_bytes(), 17);
    assert_eq!(first.live_accessible_bytes(), 24);
    assert_eq!(first.live_blocks(), 1);
    let p = block.cast::<u8>();
    // SAFETY: All published bytes are zero-initialized and uniquely owned.
    unsafe {
        assert_eq!(from_raw_parts(p.as_ptr(), 24), &[0; 24]);
        p.as_ptr().write_bytes(0x71, 24);
    }
    // SAFETY: 20/8 fits 17/8..24, the new layout is a growth; no aliases.
    let failure = unsafe { view.grow_zeroed(p, layout(20, 8), layout(23, 64)) };
    assert!(failure.is_err());
    assert_eq!(quota.stats(), first);
    // SAFETY: The refused operation preserves all old initialized bytes.
    assert_eq!(unsafe { from_raw_parts(p.as_ptr(), 24) }, &[0x71; 24]);
    standard.reject.set(true);
    // SAFETY: Same old generation after refusal and a fitting old layout.
    assert!(unsafe { view.grow_zeroed(p, layout(20, 8), layout(21, 64)) }.is_err());
    assert_eq!(quota.stats(), first);
    standard.reject.set(false);
    // SAFETY: This is still the original current block; no access via p after success.
    let grown =
        unsafe { view.grow_zeroed(p, layout(20, 8), layout(21, 64)) }.expect("one-slot resize");
    assert_eq!(standard.last_release.get(), Some(layout(17, 8)));
    assert_eq!(grown.len(), 24);
    let g = grown.cast::<u8>();
    assert!(g.addr().get().is_multiple_of(64));
    // SAFETY: The required prefix and full tail are initialized; then pass
    // an intermediate-size fitting layout rather than the true request.
    unsafe {
        let data = from_raw_parts(g.as_ptr(), 24);
        assert_eq!(&data[..20], &[0x71; 20]);
        assert_eq!(&data[20..], &[0; 4]);
        bridge.allocator().deallocate(g, layout(23, 64));
    }
    assert_eq!(standard.last_release.get(), Some(layout(21, 64)));
    assert_eq!(quota.stats(), QuotaStats::default());
    assert!(bridge.try_unbind().is_ok());
}

#[test]
fn buddy_renews_at_the_same_address_and_uses_a_new_record() {
    let mut memory = Page([MaybeUninit::uninit(); 4096]);
    let geometry = Geometry::try_new(
        BuddyOptions {
            root_order: 12,
            min_order: 4,
        },
        1,
    )
    .expect("one root");
    let buddy = Buddy::try_new_in(BufferSource::new(&mut memory.0), geometry, Inline4K::new())
        .expect("fixture");
    let quota = Quota::with_access_limit(&buddy, QuotaLimits::new(4096, 1), 4096);
    let domain = Domain::new(&quota);
    // SAFETY: Single-thread live Buddy fixture with no user callbacks;
    // geometry, private source, supported aliasing and Quota limits are fixed.
    let bridge = LocalStdBridge::<_, 1>::bounded(unsafe { StdOps::certify(domain.handle()) }, 4096);
    let a = bridge.allocator();
    let old = a.allocate_zeroed(layout(3072, 8)).expect("root");
    assert_eq!(old.len(), 4096);
    let p = old.cast::<u8>();
    let old_addr = p.addr();
    // SAFETY: These exclusive writes initialize the fitting payload and old tail.
    unsafe { p.as_ptr().write_bytes(0x3a, 4096) };
    // SAFETY: Fitting size 4080, no references to the old block survive.
    let new = unsafe { a.grow_zeroed(p, layout(4080, 8), layout(4088, 8)) }.expect("renew");
    let current = new.cast::<u8>();
    assert_eq!(new.len(), 4096);
    assert_eq!(current.addr(), old_addr);
    assert_eq!(quota.stats().live_requested_bytes(), 4088);
    // SAFETY: Read only from the new view, then shrink from a fitting layout.
    let shrunk = unsafe {
        assert_eq!(current.as_ptr().add(4079).read(), 0x3a);
        assert_eq!(current.as_ptr().add(4080).read(), 0);
        assert_eq!(current.as_ptr().add(4095).read(), 0);
        a.shrink(current, layout(4096, 8), layout(3072, 8))
    }
    .expect("same-order shrink");
    assert_eq!(quota.stats().live_requested_bytes(), 3072);
    // SAFETY: Full extent is published; only the initialized prefix is read.
    unsafe {
        assert_eq!(shrunk.cast::<u8>().as_ptr().add(3071).read(), 0x3a);
        a.deallocate(shrunk.cast(), layout(4096, 8));
    }
    assert_eq!(quota.stats(), QuotaStats::default());
}

#[test]
fn cap_table_and_unbind_keep_the_original_live_slot() {
    let mut storage = StandardStorage::new();
    let standard = Surplus::new(&mut storage);
    // SAFETY: The tested fixed backing and logs are allocation-free on valid retirement.
    let inner = unsafe { FromAllocator::with_release(&standard) };
    // SAFETY: Only fixed storage and non-panicking private metadata.
    let bridge = LocalStdBridge::<_, 1>::bounded(unsafe { StdOps::certify(inner) }, 31);
    assert!(bridge.allocator().allocate(layout(32, 1)).is_err());
    assert_eq!(standard.calls.get(), 0);
    standard.reject.set(true);
    assert!(bridge.allocator().allocate(layout(14, 2)).is_err());
    standard.reject.set(false);
    let live = bridge
        .allocator()
        .allocate_zeroed(layout(17, 8))
        .expect("vacancy returned");
    // Only one zeroed issuance succeeds; refusal on a full table never touches the endpoint.
    assert_eq!((standard.calls.get(), standard.zeroed_calls.get()), (1, 1));
    assert!(bridge.allocator().allocate_zeroed(layout(1, 1)).is_err());
    assert_eq!((standard.calls.get(), standard.zeroed_calls.get()), (1, 1));
    let bridge = bridge.try_unbind().err().expect("live bridge returned");
    // SAFETY: Only the bridge root moved, preserving all records. Pass the
    // maximal fitting layout through a newly obtained equivalent view.
    unsafe { bridge.allocator().deallocate(live.cast(), layout(31, 8)) };
    assert_eq!(standard.last_release.get(), Some(layout(17, 8)));
    assert_eq!(standard.releases.get(), 1);
    assert!(bridge.try_unbind().is_ok());
}

#[test]
fn zero_length_transitions_and_alignment_do_not_use_a_slot() {
    let mut storage = StandardStorage::new();
    let standard = Surplus::new(&mut storage);
    // SAFETY: The external paired calls and private logs meet C6.
    let ax = unsafe { FromAllocator::with_release(&standard) };
    // SAFETY: This statically checked path makes no unwinding calls.
    let bridge = LocalStdBridge::<_, 1>::exact(unsafe { StdOps::certify(ax) });
    let a = bridge.allocator();
    let pending = a.allocate(layout(1, 1)).expect("sole slot");
    let z = a
        .allocate_zeroed(Layout::new::<AlignedZst>())
        .expect("zero");
    assert_eq!(z.len(), 0);
    assert!(z.cast::<u8>().addr().get().is_multiple_of(64));
    let new_z = layout(0, 4096);
    // SAFETY: Each zero-size generation uses its own fitting layout, and
    // rejection of a growth does not consume the old zero-size generation.
    unsafe {
        let changed = a.grow(z.cast(), layout(0, 64), new_z).expect("zero align");
        assert_eq!(changed.len(), 0);
        assert!(changed.cast::<u8>().addr().get().is_multiple_of(4096));
        assert!(a.grow_zeroed(changed.cast(), new_z, layout(3, 8)).is_err());
        a.deallocate(pending.cast(), layout(1, 1));
        let b = a
            .grow_zeroed(changed.cast(), new_z, layout(3, 8))
            .expect("real block");
        assert_eq!(b.len(), 3);
        assert_eq!(from_raw_parts(b.cast::<u8>().as_ptr(), 3), &[0; 3]);
        let res = a
            .shrink(b.cast(), layout(3, 8), layout(0, 8))
            .expect("release");
        a.deallocate(res.cast(), layout(0, 8));
    }
    assert_eq!((standard.calls.get(), standard.zeroed_calls.get()), (1, 1));
    assert_eq!(standard.releases.get(), 2);
    assert!(bridge.try_unbind().is_ok());
}

#[test]
fn standard_vec_box_reborrows_and_drops_using_the_same_root() {
    let mut storage = StandardStorage::new();
    let standard = Surplus::new(&mut storage);
    // SAFETY: The external paired calls and private logs meet C6.
    let ax = unsafe { FromAllocator::with_release(&standard) };
    // SAFETY: This import uses fixed storage and non-unwinding operations.
    let root = LocalStdBridge::<_, 3>::exact(unsafe { StdOps::certify(ax) });
    let mut vec = Vec::new_in(root.allocator());
    vec.try_reserve_exact(3).expect("first reserve");
    vec.extend_from_slice(&[2_u32, 3, 5]);
    vec.try_reserve_exact(12).expect("growth");
    assert_eq!(vec.as_slice(), &[2_u32, 3, 5]);
    vec.shrink_to_fit();
    let drops = Cell::new(0);
    let mut boxed = Box::new_in(Drops(&drops), root.allocator());
    let narrow = &mut *boxed;
    assert_eq!(narrow.0.get(), 0);
    let (ptr, allocator) = Box::into_non_null_with_allocator(boxed);
    // SAFETY: This is exactly the unmodified, uniquely owned value and its
    // original equivalent allocation handle, taken by the standard raw API.
    drop(unsafe { Box::from_non_null_in(ptr, allocator) });
    assert_eq!(drops.get(), 1);
    drop(vec);
    assert_eq!(standard.releases.get(), standard.calls.get());
    let before = standard.calls.get();
    let mut z = Vec::new_in(root.allocator());
    z.push(CountedZst);
    z.push(CountedZst);
    assert_eq!(z.capacity(), usize::MAX);
    drop(z);
    drop(Box::new_in(CountedZst, root.allocator()));
    assert_eq!(ZST_DROPS.with(Cell::get), 3);
    assert_eq!(standard.calls.get(), before);
}

#[test]
fn equal_fitting_layouts_redeem_different_original_requests() {
    let mut storage = StandardStorage::new();
    let standard = Surplus::new(&mut storage);
    // SAFETY: Retirement updates only a slot flag and fixed instrumentation.
    let ax = unsafe { FromAllocator::with_release(&standard) };
    // SAFETY: The certified Standard import contains no unwinding operation.
    let root = LocalStdBridge::<_, 2>::bounded(unsafe { StdOps::certify(ax) }, 24);
    let a = root.allocator();
    let one = a.allocate(layout(17, 8)).expect("first");
    let two = a.allocate(layout(24, 8)).expect("second");
    assert_ne!(one.cast::<u8>().addr(), two.cast::<u8>().addr());
    assert_eq!(one.len(), two.len());
    // SAFETY: Both records have the same valid fitting layout, but distinct
    // ownership and original requests. No other consumer holds a reference.
    unsafe { a.deallocate(one.cast(), layout(24, 8)) };
    assert_eq!(standard.last_release.get(), Some(layout(17, 8)));
    // SAFETY: The second record is still uniquely live in the same root.
    unsafe { root.allocator().deallocate(two.cast(), layout(24, 8)) };
    assert_eq!(standard.last_release.get(), Some(layout(24, 8)));
    assert!(root.try_unbind().is_ok());
}

#[test]
fn an_element_unwinds_outside_the_allocating_and_retiring_methods() {
    let mut storage = StandardStorage::new();
    let standard = Surplus::new(&mut storage);
    // SAFETY: Fixed backing and bookkeeping meet C6.
    let ax = unsafe { FromAllocator::with_release(&standard) };
    // SAFETY: This path contains no user destructors and does not unwind.
    let root = LocalStdBridge::<_, 1>::exact(unsafe { StdOps::certify(ax) });
    let result = catch_unwind(AssertUnwindSafe(|| {
        // A nonzero backing allocation with a ZST destructor forces both
        // paths to execute; the destructor itself runs in Box, not the bridge.
        drop(Box::new_in((PanickingDrop, 7_u8), root.allocator()))
    }));
    assert!(result.is_err());
    assert_eq!(standard.releases.get(), 1);
    assert!(root.try_unbind().is_ok());
}
