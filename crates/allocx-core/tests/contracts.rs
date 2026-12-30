use core::{
    alloc::Layout,
    cell::{Cell, UnsafeCell},
    mem::MaybeUninit,
    ptr::NonNull,
};
use std::slice;

use allocx_core::{
    AllocError, AllocErrorKind, AllocGoal, AllocRequest, AllocRequestError, Allocate,
    BackendDomain, BackendError, ErrorFlags, ExactOnly, InPlaceResize, Inspect, InspectCounter,
    InspectNodeIndex, InspectOutput, InspectOutputError, LiveBlock, MemoryStats, MemoryStatsParts,
    Release, ReserveError, ResizeRange, Trim, TrimError, TrimReport, replace_via_copy,
    validate_resize_ranges,
};

const BUFFER_ALIGNMENT: usize = 16;
const BUFFER_SIZE: usize = 32;
const INITIAL_BYTE: u8 = 0xA5;

#[repr(C, align(16))]
struct AlignedBuffer {
    prefix: [u8; BUFFER_ALIGNMENT],
    payload: [u8; BUFFER_SIZE],
}

struct BufferAllocator<'a> {
    buffer: &'a UnsafeCell<AlignedBuffer>,
    allocated: Cell<bool>,
    ordinary: Cell<usize>,
    zeroed: Cell<usize>,
}

struct NativeZero<'a, 'b>(&'a BufferAllocator<'b>);

impl<'a> BufferAllocator<'a> {
    fn new(buffer: &'a mut UnsafeCell<AlignedBuffer>) -> Self {
        Self {
            buffer,
            allocated: Cell::new(false),
            ordinary: Cell::new(0),
            zeroed: Cell::new(0),
        }
    }

    fn payload(&self) -> NonNull<u8> {
        // SAFETY: Address the field without borrowing it or any live payload bytes.
        unsafe { NonNull::new_unchecked((&raw mut (*self.buffer.get()).payload).cast()) }
    }

    fn issue(&self, goal: AllocGoal, zeroed: bool) -> Result<LiveBlock, AllocError> {
        let usable = BUFFER_SIZE - 4; // Physical guard follows the final possible grant.
        let request = goal.request();
        if request.layout().size() > usable || request.layout().align() > BUFFER_ALIGNMENT {
            return Err(AllocError::unsupported_layout());
        }
        if self.allocated.replace(true) {
            return Err(AllocError::exhausted());
        }
        let pointer = self.payload();
        let grant = goal.ceiling().min(usable);
        // SAFETY: The backing is fixed and aligned independently of this handle;
        // the flag guards its one live grant. The final guard bytes are never issued.
        unsafe {
            if zeroed {
                pointer.as_ptr().write_bytes(0, grant);
            }
            Ok(LiveBlock::issue(pointer, goal, grant))
        }
    }
}

// SAFETY: Exclusive admission to the borrowed backing. The inherited hook
// clears only the returned grant, without any retirement capability.
unsafe impl Allocate for BufferAllocator<'_> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.ordinary.set(self.ordinary.get() + 1);
        self.issue(goal, false)
    }
}

// SAFETY: Same single admission and storage; the override initializes exactly
// the issued prefix before returning its receipt.
unsafe impl Allocate for NativeZero<'_, '_> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.0.try_allocate(goal)
    }

    fn try_allocate_zeroed(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.0.zeroed.set(self.0.zeroed.get() + 1);
        self.0.issue(goal, true)
    }
}

#[test]
fn allocation_request_rejects_zero_and_preserves_valid_layout() {
    let zero = match Layout::from_size_align(0, 8) {
        Ok(layout) => layout,
        Err(_) => panic!("test layout must be valid"),
    };
    assert_eq!(
        AllocRequest::try_new(zero),
        Err(AllocRequestError::ZeroSize)
    );

    let layout = match Layout::from_size_align(24, 16) {
        Ok(layout) => layout,
        Err(_) => panic!("test layout must be valid"),
    };
    let request = match AllocRequest::try_new(layout) {
        Ok(request) => request,
        Err(_) => panic!("test request must be non-zero"),
    };
    assert_eq!(request.layout(), &layout);
}

#[test]
fn errors_are_fixed_and_reserve_conversion_is_lossless() {
    let alloc_error = AllocError::backend(BackendDomain::posix_errno(), 17);
    assert_eq!(
        ReserveError::from(alloc_error),
        ReserveError::Alloc(alloc_error)
    );
    assert!(alloc_error.to_string().contains("domain 1, code 17"));
}

fn assert_single_cause(error: AllocError, kind: AllocErrorKind, flag: ErrorFlags) {
    assert_eq!(error.kind(), kind);
    assert_eq!(error.flags(), flag);
    assert_eq!(error.first_cause(), error.final_cause());
    assert_eq!(error.failure_count(), 1);
    assert!(!error.context_truncated());
    assert_eq!(error.first_cause().backend(), None);
}

#[test]
fn direct_errors_have_one_cause_and_one_category_flag() {
    assert_single_cause(
        AllocError::exhausted(),
        AllocErrorKind::Exhausted,
        ErrorFlags::exhausted(),
    );
    assert_single_cause(
        AllocError::unsupported_layout(),
        AllocErrorKind::UnsupportedLayout,
        ErrorFlags::unsupported_layout(),
    );
    assert_single_cause(
        AllocError::quota_exceeded(),
        AllocErrorKind::QuotaExceeded,
        ErrorFlags::quota_exceeded(),
    );
    assert_single_cause(
        AllocError::metadata_exhausted(),
        AllocErrorKind::MetadataExhausted,
        ErrorFlags::metadata_exhausted(),
    );
    assert_single_cause(
        AllocError::would_block(),
        AllocErrorKind::WouldBlock,
        ErrorFlags::would_block(),
    );
    assert_single_cause(
        AllocError::corrupt_state(),
        AllocErrorKind::CorruptState,
        ErrorFlags::corrupt_state(),
    );

    let domain = BackendDomain::posix_errno();
    let backend = AllocError::backend(domain, -17);
    assert_eq!(backend.kind(), AllocErrorKind::Backend);
    assert_eq!(backend.flags(), ErrorFlags::backend());
    assert_eq!(
        backend.first_cause().backend(),
        Some(BackendError::new(domain, -17))
    );
}

#[test]
fn backend_domains_validate_custom_values_and_preserve_codes() {
    assert_eq!(BackendDomain::unknown().value(), 0);
    assert_eq!(BackendDomain::posix_errno().value(), 1);
    assert_eq!(BackendDomain::windows_last_error().value(), 2);
    assert_eq!(BackendDomain::wasi_errno().value(), 3);
    assert_eq!(BackendDomain::custom(127), None);
    assert_eq!(
        BackendDomain::custom(128).map(BackendDomain::value),
        Some(128)
    );
    assert_eq!(
        BackendDomain::custom(u8::MAX).map(BackendDomain::value),
        Some(u8::MAX)
    );
}

#[test]
fn merged_errors_keep_end_causes_and_union_category_flags() {
    let primary = AllocError::quota_exceeded();
    let secondary = AllocError::exhausted().with_prior(primary);
    assert_eq!(secondary.kind(), AllocErrorKind::Exhausted);
    assert_eq!(
        secondary.first_cause().kind(),
        AllocErrorKind::QuotaExceeded
    );
    assert_eq!(secondary.final_cause().kind(), AllocErrorKind::Exhausted);
    assert!(secondary.flags().contains(ErrorFlags::quota_exceeded()));
    assert!(secondary.flags().contains(ErrorFlags::exhausted()));
    assert_eq!(secondary.failure_count(), 2);
    assert!(!secondary.context_truncated());

    let domain = BackendDomain::wasi_errno();
    let nested = AllocError::backend(domain, 21).with_prior(secondary);
    assert_eq!(nested.first_cause().kind(), AllocErrorKind::QuotaExceeded);
    assert_eq!(nested.final_cause().kind(), AllocErrorKind::Backend);
    assert_eq!(nested.failure_count(), 3);
    assert!(nested.context_truncated());
    assert!(nested.flags().contains(ErrorFlags::quota_exceeded()));
    assert!(nested.flags().contains(ErrorFlags::exhausted()));
    assert!(nested.flags().contains(ErrorFlags::backend()));
    assert_eq!(
        nested.final_cause().backend(),
        Some(BackendError::new(domain, 21))
    );
}

#[test]
fn unavailable_statistics_remain_unknown() {
    let stats = MemoryStats::from_parts(MemoryStatsParts::default());
    assert_eq!(stats.live_requested_bytes(), None);
    assert_eq!(stats.live_blocks(), None);
    assert!(!stats.counters_saturated());
}

fn check_zeroed(endpoint: &dyn Allocate, storage: &BufferAllocator<'_>, goal: AllocGoal, g: usize) {
    let live = endpoint.try_allocate_zeroed(goal).expect("fresh fixture");
    assert_eq!(live.request(), goal.request());
    assert_eq!(live.granted_len(), g);
    assert_eq!(live.pointer(), storage.payload());
    assert_eq!(
        endpoint
            .try_allocate_zeroed(goal)
            .expect_err("sole slot is live"),
        AllocError::exhausted()
    );
    // SAFETY: The fixture initialized its entire physical backing with poison.
    // The owner performs no more writes or claims; only the fixture, not a client
    // extending its receipt, inspects the canary beyond the public grant.
    let bytes = unsafe { slice::from_raw_parts(storage.payload().as_ptr(), BUFFER_SIZE) };
    // SAFETY: The prefix belongs to the fixture and does not overlap the live block.
    assert_eq!(
        unsafe { (*storage.buffer.get()).prefix },
        [INITIAL_BYTE; BUFFER_ALIGNMENT]
    );
    assert!(bytes[..g].iter().all(|&b| b == 0));
    assert!(bytes[g..].iter().all(|&b| b == INITIAL_BYTE));
    assert!(storage.allocated.get());
}

#[test]
fn zeroed_endpoints_initialize_the_grant_without_touching_the_guard() {
    let request = AllocRequest::try_new(Layout::new::<u64>()).expect("nonzero");
    for (ceiling, grant) in [(8, 8), (19, 19), (28, 28), (32, 28)] {
        let goal = request.with_ceiling(ceiling).expect("valid ceiling");
        for mode in 0..4 {
            let mut buffer = UnsafeCell::new(AlignedBuffer {
                prefix: [INITIAL_BYTE; BUFFER_ALIGNMENT],
                payload: [INITIAL_BYTE; BUFFER_SIZE],
            });
            let issuer = BufferAllocator::new(&mut buffer);
            let mut native = NativeZero(&issuer);
            match mode {
                0 => check_zeroed(&issuer, &issuer, goal, grant),
                1 => {
                    let shared = &native;
                    check_zeroed(&shared, &issuer, goal, grant);
                }
                2 => {
                    let exclusive = &mut native;
                    check_zeroed(&exclusive, &issuer, goal, grant);
                }
                _ => check_zeroed(&ExactOnly::new(&native), &issuer, goal, 8),
            }
            let calls = (issuer.ordinary.get(), issuer.zeroed.get());
            assert_eq!(calls, if mode == 0 { (2, 0) } else { (0, 2) });
        }
    }
}

#[repr(align(16))]
struct ForwardRegion([MaybeUninit<u8>; 32]);

struct ForwardAllocator {
    region: UnsafeCell<ForwardRegion>,
    last_goal: Cell<Option<AllocGoal>>,
    active: Cell<bool>,
    request: Cell<Option<AllocRequest>>,
}

impl ForwardAllocator {
    fn new() -> Self {
        Self {
            region: UnsafeCell::new(ForwardRegion([const { MaybeUninit::uninit() }; 32])),
            last_goal: Cell::new(None),
            active: Cell::new(false),
            request: Cell::new(None),
        }
    }
}

// SAFETY: This test allocator lends one aligned region at a time and rejects requests outside it.
unsafe impl Allocate for ForwardAllocator {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.last_goal.set(Some(goal));
        let request = goal.request();
        if request.layout().size() > 32 || request.layout().align() > 16 {
            return Err(AllocError::unsupported_layout());
        }
        if self.active.get() {
            return Err(AllocError::exhausted());
        }
        // SAFETY: `active` gives this call exclusive access to the single test region.
        let pointer = unsafe { (*self.region.get()).0.as_mut_ptr().cast::<u8>() };
        let pointer = NonNull::new(pointer).ok_or(AllocError::corrupt_state())?;
        self.active.set(true);
        self.request.set(Some(request));
        {
            // SAFETY: The fresh disjoint allocation meets the exact layout.
            Ok(unsafe { LiveBlock::issue(pointer, goal, goal.request().layout().size()) })
        }
    }
}

// SAFETY: The only valid release is the exact live request returned by the allocator above.
unsafe impl Release for ForwardAllocator {
    unsafe fn release(&self, current: LiveBlock) {
        let request = current.request();
        let pointer = current.pointer();

        // SAFETY: The test invokes this only with the uniquely owned pointer and original request.
        let expected = unsafe { (*self.region.get()).0.as_mut_ptr().cast::<u8>() };
        if pointer.as_ptr() == expected && self.request.get() == Some(request) {
            self.active.set(false);
            self.request.set(None);
        }
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        validate_resize_ranges(current, goal, ranges)?;
        self.last_goal.set(Some(goal));
        let old = current.request();
        let new = goal.request();
        let pointer = current.pointer();

        let expected = unsafe { (*self.region.get()).0.as_mut_ptr().cast::<u8>() };
        if pointer.as_ptr() != expected || self.request.get() != Some(old) {
            return Err(AllocError::corrupt_state());
        }
        if new.layout().size() > BUFFER_SIZE || new.layout().align() > BUFFER_ALIGNMENT {
            return Err(AllocError::unsupported_layout());
        }
        if ranges
            .iter()
            .any(|range| range.source_offset != range.destination_offset)
        {
            // SAFETY: The helper preserves the old single-slot owner if its replacement cannot fit.
            return unsafe { replace_via_copy(self, current, goal, ranges) };
        }
        self.request.set(Some(new));
        // SAFETY: The unique slot now belongs to the new exact layout.
        *current = unsafe { LiveBlock::issue(pointer, goal, new.layout().size()) };
        Ok(())
    }
}

// SAFETY: The fixture has a single stable 32-byte region, so an accepted in-place request keeps
// the original address and still lies within that region.
unsafe impl InPlaceResize for ForwardAllocator {
    unsafe fn try_resize_in_place(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
    ) -> Result<(), AllocError> {
        self.last_goal.set(Some(goal));
        let old = current.request();
        let new = goal.request();
        let pointer = current.pointer();

        let expected = unsafe { (*self.region.get()).0.as_mut_ptr().cast::<u8>() };
        if pointer.as_ptr() != expected || self.request.get() != Some(old) {
            return Err(AllocError::corrupt_state());
        }
        if new.layout().size() > BUFFER_SIZE || new.layout().align() > BUFFER_ALIGNMENT {
            return Err(AllocError::unsupported_layout());
        }
        self.request.set(Some(new));
        // SAFETY: The unique slot now belongs to the new exact layout.
        *current = unsafe { LiveBlock::issue(pointer, goal, new.layout().size()) };
        Ok(())
    }
}

// SAFETY: This fixed-region allocator has no independently reclaimable storage; trim reports
// zero progress and leaves its one live allocation untouched.
unsafe impl Trim for ForwardAllocator {
    fn try_trim(&mut self, _target_bytes: usize) -> Result<TrimReport, TrimError> {
        Ok(TrimReport::default())
    }
}

impl Inspect for ForwardAllocator {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            live_requested_bytes: self.request.get().map(|request| request.layout().size()),
            live_blocks: Some(usize::from(self.active.get())),
            retained_bytes: Some(BUFFER_SIZE),
            ..MemoryStatsParts::default()
        });
        output.push_node("allocx-core-test::ForwardAllocator", None, parent, stats);
    }
}

struct InspectLeaf;

impl Inspect for InspectLeaf {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        output.push_node(
            "allocx-core-test::leaf",
            None,
            parent,
            MemoryStats::default(),
        );
    }
}

struct InspectTree {
    leaf: InspectLeaf,
}

impl Inspect for InspectTree {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let Some(root) = output.push_node(
            "allocx-core-test::tree",
            None,
            parent,
            MemoryStats::default(),
        ) else {
            return;
        };
        output.push_counter(root, "allocx-core-test::events", 3, false);
        self.leaf.inspect(output, Some(root));
    }
}

#[test]
fn reference_forwarding_keeps_the_original_allocation_domain() {
    let allocator = ForwardAllocator::new();
    let layout = match Layout::from_size_align(24, 16) {
        Ok(layout) => layout,
        Err(_) => panic!("test layout must be valid"),
    };
    let request = match AllocRequest::try_new(layout) {
        Ok(request) => request,
        Err(_) => panic!("test request must be non-zero"),
    };
    let handle = &allocator;
    let pointer = match handle.try_allocate(request.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("forwarded allocation must succeed"),
    };
    assert!(allocator.active.get());

    let moved_handle = handle;
    // SAFETY: The forwarded handle still points to the exact allocator that created this block.
    unsafe { moved_handle.release(pointer) };
    assert!(!allocator.active.get());
}

#[test]
fn mutable_references_forward_each_optional_capability() {
    fn assert_shared_capabilities<A>()
    where
        A: Allocate + Release + InPlaceResize + Inspect,
        for<'a> &'a A: Allocate + Release + InPlaceResize + Inspect,
    {
    }

    fn assert_mutable_capabilities<A>()
    where
        A: Allocate + Release + InPlaceResize + Trim + Inspect,
        for<'a> &'a mut A: Allocate + Release + InPlaceResize + Trim + Inspect,
    {
    }

    assert_shared_capabilities::<ForwardAllocator>();
    assert_mutable_capabilities::<ForwardAllocator>();

    let mut allocator = ForwardAllocator::new();
    let old = match AllocRequest::try_new(
        Layout::from_size_align(16, 8).unwrap_or_else(|_| panic!("layout must be valid")),
    ) {
        Ok(request) => request,
        Err(_) => panic!("request must be non-zero"),
    };
    let resized = match AllocRequest::try_new(
        Layout::from_size_align(24, 8).unwrap_or_else(|_| panic!("layout must be valid")),
    ) {
        Ok(request) => request,
        Err(_) => panic!("request must be non-zero"),
    };
    let shrunk = match AllocRequest::try_new(
        Layout::from_size_align(8, 8).unwrap_or_else(|_| panic!("layout must be valid")),
    ) {
        Ok(request) => request,
        Err(_) => panic!("request must be non-zero"),
    };
    let mut handle: &mut ForwardAllocator = &mut allocator;
    let mut pointer = match Allocate::try_allocate(&handle, old.exact()) {
        Ok(pointer) => pointer,
        Err(_) => panic!("mutable reference allocation must succeed"),
    };
    // SAFETY: The exact live block and requests are forwarded through the mutable reference.
    match unsafe { Release::try_resize(&handle, &mut pointer, resized.exact(), &[]) } {
        Ok(pointer) => pointer,
        Err(_) => panic!("mutable reference resize must succeed"),
    };
    // SAFETY: The resized block remains uniquely owned and the reference preserves its domain.
    if unsafe { InPlaceResize::try_resize_in_place(&handle, &mut pointer, shrunk.exact()) }.is_err()
    {
        panic!("mutable reference in-place resize must succeed");
    }
    let mut nodes = [None; 1];
    let mut counters = [None; 0];
    let mut output = match InspectOutput::new(&mut nodes, &mut counters) {
        Ok(output) => output,
        Err(_) => panic!("empty inspect buffers must be accepted"),
    };
    output.capture(&handle);
    assert_eq!(output.report().nodes_written(), 1);
    // SAFETY: This is the unique block returned by the same allocation domain with `shrunk`.
    unsafe { Release::release(&handle, pointer) };
    assert_eq!(Trim::try_trim(&mut handle, 0), Ok(TrimReport::default()));
}

#[test]
fn inspect_output_keeps_valid_prefixes_and_reports_each_capacity() {
    let tree = InspectTree { leaf: InspectLeaf };
    let mut nodes = [None; 4];
    let mut counters = [None; 2];
    let mut output = match InspectOutput::new(&mut nodes, &mut counters) {
        Ok(output) => output,
        Err(_) => panic!("empty inspect buffers must be accepted"),
    };
    let first = output.capture(&tree);
    assert_eq!(first.nodes_written(), 2);
    assert_eq!(first.counters_written(), 1);
    assert!(!first.nodes_truncated());
    assert!(!first.counters_truncated());
    let root = output.nodes().first().and_then(Option::as_ref);
    let child = output.nodes().get(1).and_then(Option::as_ref);
    assert_eq!(
        root.map(|node| node.component()),
        Some("allocx-core-test::tree")
    );
    assert_eq!(
        child
            .and_then(|node| node.parent())
            .map(InspectNodeIndex::as_usize),
        Some(0)
    );
    assert_eq!(
        output.counter(0).map(|counter| counter.name()),
        Some("allocx-core-test::events")
    );

    let second = output.capture(&tree);
    assert_eq!(second.nodes_written(), 4);
    assert_eq!(second.counters_written(), 2);
    assert_eq!(
        output
            .nodes()
            .get(2)
            .and_then(Option::as_ref)
            .and_then(|node| node.parent()),
        None
    );

    let mut short_nodes = [None; 1];
    let mut enough_counters = [None; 1];
    let mut short_output = match InspectOutput::new(&mut short_nodes, &mut enough_counters) {
        Ok(output) => output,
        Err(_) => panic!("empty inspect buffers must be accepted"),
    };
    let report = short_output.capture(&tree);
    assert_eq!(report.nodes_written(), 1);
    assert!(report.nodes_truncated());
    assert!(!report.counters_truncated());

    let mut enough_nodes = [None; 2];
    let mut short_counters: [Option<InspectCounter>; 0] = [];
    let mut short_counter_output = match InspectOutput::new(&mut enough_nodes, &mut short_counters)
    {
        Ok(output) => output,
        Err(_) => panic!("empty inspect buffers must be accepted"),
    };
    let report = short_counter_output.capture(&tree);
    assert_eq!(report.nodes_written(), 2);
    assert!(report.counters_truncated());
    assert!(!report.nodes_truncated());
    assert_eq!(
        InspectOutput::new(&mut nodes, &mut counters).err(),
        Some(InspectOutputError::NodesNotEmpty)
    );
}

#[test]
fn checked_resize_mappings_accept_only_two_disjoint_sets_within_bounds() {
    let request =
        |n| AllocRequest::try_new(Layout::from_size_align(n, 1).expect("layout")).expect("nonzero");
    let range = |source_offset, destination_offset, len| ResizeRange {
        source_offset,
        destination_offset,
        len,
    };
    let a = ForwardAllocator::new();
    let live = a.try_allocate(request(8).exact()).expect("source");
    let validate =
        |ranges: &[ResizeRange]| validate_resize_ranges(&live, request(10).exact(), ranges);
    assert_eq!(validate(&[]), Ok(()));
    assert_eq!(
        validate(&[range(8, 10, 0), range(0, 4, 4), range(4, 0, 4)]),
        Ok(())
    );
    assert_eq!(validate(&[range(0, 2, 8), range(1, 1, 0)]), Ok(()));
    for bad in [
        range(9, 0, 0),
        range(0, 11, 0),
        range(8, 0, 1),
        range(0, 10, 1),
        range(usize::MAX, 0, 1),
        range(0, usize::MAX, 1),
    ] {
        assert_eq!(validate(&[bad]), Err(AllocError::corrupt_state()));
    }
    for overlapping in [range(3, 6, 2), range(4, 5, 2)] {
        assert_eq!(
            validate(&[range(0, 2, 4), range(4, 6, 0), overlapping]),
            Err(AllocError::corrupt_state())
        );
    }
    // SAFETY: No accesses remain; validation did not modify the record.
    unsafe { a.release(live) };
}

#[test]
fn exact_only_caps_every_issuance_without_broadening_trim_or_changing_the_domain() {
    let mut host = ForwardAllocator::new();
    let small = AllocRequest::try_new(Layout::new::<u64>()).expect("eight bytes");
    let larger = AllocRequest::try_new(Layout::new::<[u64; 2]>()).expect("sixteen bytes");
    let adapter = ExactOnly::new(&host);
    let mut block = adapter
        .try_allocate(small.with_ceiling(32).expect("valid"))
        .expect("fresh");
    assert_eq!(host.last_goal.get(), Some(small.exact()));
    // SAFETY: One current record and no initialized values or outstanding borrows.
    unsafe {
        adapter
            .try_resize(&mut block, larger.with_ceiling(32).expect("valid"), &[])
            .expect("resize");
    }
    assert_eq!(host.last_goal.get(), Some(larger.exact()));
    let address = block.pointer();
    // SAFETY: The caller owns the current generation and there are no surviving typed values.
    unsafe {
        adapter
            .try_resize_in_place(&mut block, small.with_ceiling(32).expect("valid"))
            .expect("narrow");
    }
    assert_eq!(block.pointer(), address);
    assert_eq!(block.granted_len(), 8);
    // SAFETY: Return the sole current receipt to the same wrapped issuer.
    unsafe {
        adapter.release(block);
    }
    assert_eq!(
        ExactOnly::new(&mut host).try_trim(1),
        Ok(TrimReport::default())
    );
    assert_eq!(host.last_goal.get(), Some(small.exact()));
    assert!(!host.active.get());
}
