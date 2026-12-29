use std::{
    alloc::Layout,
    cell::Cell,
    marker::PhantomData,
    mem::MaybeUninit,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::NonNull,
};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, BackendDomain, LiveBlock, RawBuffer, Release,
    ResizeRange, Trim, TrimError, TrimReport, Zeroed, validate_resize_ranges,
};
use allocx_shard::{ConfigError, FixedHome, HomeHint, ProbePolicy, ShardedAllocator, Window};

const RING: ProbePolicy = ProbePolicy::ProbeExhausted { attempts: 3 };

#[repr(align(128))]
#[derive(Clone, Copy)]
struct Bytes([MaybeUninit<u8>; 128]);

#[derive(Default)]
struct Oracle {
    attempts: Cell<usize>,
    releases: Cell<usize>,
    mismatches: Cell<usize>,
    live: [Cell<Option<AllocRequest>>; 3],
    errors: [Cell<Option<AllocError>>; 3],
}

// One fixed slot in an exclusive slice. The test never derives an expected
// owner from the implementation's windows or from the current selector.
struct Endpoint<'a> {
    id: usize,
    oracle: &'a Oracle,
    base: NonNull<u8>,
    _bytes: PhantomData<&'a mut Bytes>,
}

impl<'a> Endpoint<'a> {
    fn new(bytes: &'a mut Bytes, id: usize, oracle: &'a Oracle) -> Self {
        Self {
            id,
            oracle,
            base: NonNull::from(&mut bytes.0).cast(),
            _bytes: PhantomData,
        }
    }

    fn window(&self) -> Window {
        Window::new(self.base.addr().get(), 128)
    }
}

// SAFETY: The sole slot has a stable aligned exclusive backing. Successful
// calls mark it occupied until the exact allocation is returned.
unsafe impl Allocate for Endpoint<'_> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        let calls = &self.oracle.attempts;
        calls.set(calls.get().wrapping_mul(10).wrapping_add(self.id + 1));
        if let Some(error) = self.oracle.errors[self.id].get() {
            return Err(error);
        }
        if request.layout().align() > 128 || request.layout().size() > 128 {
            return Err(AllocError::unsupported_layout());
        }
        let live = &self.oracle.live[self.id];
        if live.get().is_some() {
            return Err(AllocError::exhausted());
        }
        live.set(Some(request));
        // SAFETY: The only slot is aligned, large enough and marked live.
        Ok(unsafe { LiveBlock::issue(self.base, goal, goal.ceiling().min(128)) })
    }
}

// SAFETY: The originating endpoint is the only one which can make its slot
// reusable. It checks the complete request and never touches payload bytes.
unsafe impl Release for Endpoint<'_> {
    unsafe fn release(&self, block: LiveBlock) {
        let request = block.request();
        let ptr = block.pointer();
        let live = &self.oracle.live[self.id];
        if self.base != ptr || live.get() != Some(request) {
            let faults = &self.oracle.mismatches;
            faults.set(faults.get().saturating_add(1));
            return;
        }
        live.set(None);
        let calls = &self.oracle.releases;
        calls.set(calls.get().wrapping_mul(10).wrapping_add(self.id + 1));
    }
}

// SAFETY: This test endpoint never touches a live allocation on trim.
unsafe impl Trim for Endpoint<'_> {
    fn try_trim(&mut self, target: usize) -> Result<TrimReport, TrimError> {
        if target == 0 {
            return Ok(TrimReport::new(0, 0));
        }
        Err(TrimError::new(
            TrimReport::new(0, 0),
            AllocError::would_block(),
        ))
    }
}

#[derive(Default)]
struct Hint {
    next: Cell<usize>,
    calls: Cell<usize>,
    fail: Cell<bool>,
}

impl HomeHint for &Hint {
    fn hint(&self, _: AllocRequest) -> usize {
        self.calls.set(self.calls.get() + 1);
        assert!(!self.fail.get(), "injected selector panic");
        self.next.get()
    }
}

fn request(size: usize, align: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(size, align).expect("layout")).expect("nonzero")
}

fn storage() -> [Bytes; 3] {
    [Bytes([MaybeUninit::new(0x5a); 128]); 3]
}

fn build<'a, H: HomeHint>(
    bytes: &'a mut [Bytes; 3],
    oracle: &'a Oracle,
    home: H,
    policy: ProbePolicy,
) -> ShardedAllocator<Endpoint<'a>, 3, H> {
    let [one, two, three] = bytes;
    let endpoints = [
        Endpoint::new(one, 0, oracle),
        Endpoint::new(two, 1, oracle),
        Endpoint::new(three, 2, oracle),
    ];
    let windows = endpoints.each_ref().map(Endpoint::window);
    // SAFETY: Consecutive disjoint exclusive slots, no reset path or aliases.
    unsafe { ShardedAllocator::try_windows(endpoints, windows, home, policy) }.expect("valid")
}

#[test]
fn construction_checks_empty_bad_indices_limits_and_returns_inputs() {
    let home = FixedHome::default();
    // SAFETY: Empty input cannot publish an allocator.
    let empty = unsafe {
        ShardedAllocator::<Endpoint<'_>, 0>::try_windows([], [], home, ProbePolicy::OnlyHome)
    };
    assert_eq!(empty.err().expect("empty").cause(), ConfigError::Empty);
    let mut bytes = storage();
    let oracle = Oracle::default();
    let a = Endpoint::new(&mut bytes[0], 0, &oracle);
    let w = a.window();
    // SAFETY: One stable full private window; invalid home is checked.
    let error = unsafe { ShardedAllocator::try_windows([a], [w], FixedHome::new(1), RING) }
        .err()
        .expect("invalid attempts");
    assert_eq!(error.cause(), ConfigError::InvalidAttempts);
    let (endpoints, rejected) = error.into_parts();
    // SAFETY: Same recovered endpoint and window.
    let error =
        unsafe { ShardedAllocator::try_windows(endpoints, [w], rejected, ProbePolicy::OnlyHome) }
            .err()
            .expect("invalid home");
    assert_eq!(error.cause(), ConfigError::InvalidHome);
    let (endpoints, _) = error.into_parts();
    // SAFETY: Same checked backing. A zero probe count must be rejected.
    let policy = ProbePolicy::ProbeExhausted { attempts: 0 };
    let error = unsafe { ShardedAllocator::try_windows(endpoints, [w], home, policy) }
        .err()
        .expect("invalid attempts");
    assert_eq!(error.cause(), ConfigError::InvalidAttempts);
    let (endpoints, _) = error.into_parts();
    // SAFETY: The recovered endpoint still exclusively borrows the exact slot.
    let mut root =
        unsafe { ShardedAllocator::try_windows(endpoints, [w], home, ProbePolicy::OnlyHome) }
            .expect("recovered");
    assert!(root.lane(1).is_none());
    assert_eq!(root.window(1), None);
    assert_eq!(root.try_trim_shard(1, 1), None);
    assert_eq!(root.try_trim_shard(0, 0), Some(Ok(TrimReport::new(0, 0))));
    assert_eq!(
        root.try_trim_shard(0, 1),
        Some(Err(TrimError::new(
            TrimReport::new(0, 0),
            AllocError::would_block()
        )))
    );
    let req = request(128, 128);
    let block = root.try_allocate(req.exact()).expect("whole slot");
    assert_eq!(
        root.try_allocate(req.exact()).err(),
        Some(AllocError::exhausted())
    );
    // SAFETY: Unique allocation from the recovered endpoint.
    unsafe { root.release(block) };
    assert_eq!(oracle.mismatches.get(), 0);
}

#[test]
fn placement_hints_are_not_ownership_or_release_callbacks() {
    let mut bytes = storage();
    let oracle = Oracle::default();
    let hint = Hint::default();
    let root = build(&mut bytes, &oracle, &hint, RING);
    let req = request(5, 4);
    hint.next.set(usize::MAX);
    let first = root.try_allocate(req.exact()).expect("first");
    assert_eq!(oracle.attempts.get(), 1 + usize::MAX % 3);
    hint.fail.set(true);
    assert!(catch_unwind(AssertUnwindSafe(|| root.try_allocate(req.exact()))).is_err());
    assert_eq!(oracle.attempts.get(), 1 + usize::MAX % 3);
    let second = root
        .lane(2)
        .expect("lane")
        .try_allocate(req.exact())
        .expect("second");
    let moved = root;
    // SAFETY: After moving the root, both live blocks are still unique.
    unsafe {
        moved.lane(1).expect("lane").release(first);
        moved.release(second);
    }
    assert_eq!(oracle.releases.get(), (1 + usize::MAX % 3) * 10 + 3);
    assert_eq!(hint.calls.get(), 2);
    assert_eq!(oracle.mismatches.get(), 0);
    let _zst = RawBuffer::<(), _>::try_with_capacity(128, &moved).expect("ZST");
    assert_eq!(hint.calls.get(), 2);
}

#[test]
fn ring_order_and_error_history_never_probe_non_exhaustion() {
    let mut bytes = storage();
    let oracle = Oracle::default();
    let root = build(&mut bytes, &oracle, FixedHome::new(2), RING);
    let req = request(16, 8);
    let exhausted = AllocError::exhausted();
    oracle.errors[2].set(Some(exhausted));
    for stop in [
        AllocError::metadata_exhausted(),
        AllocError::quota_exceeded(),
        AllocError::unsupported_layout(),
        AllocError::would_block(),
        AllocError::backend(BackendDomain::posix_errno(), 17),
        AllocError::corrupt_state(),
        exhausted.with_prior(AllocError::would_block()),
        AllocError::would_block().with_prior(exhausted),
    ] {
        oracle.errors[0].set(Some(stop));
        assert_eq!(
            root.try_allocate(req.exact()).err(),
            Some(stop.with_prior(exhausted))
        );
        assert_eq!(oracle.attempts.replace(0), 31);
    }
    oracle.errors[0].set(Some(exhausted));
    let ptr = root.try_allocate(req.exact()).expect("third candidate");
    assert_eq!(oracle.attempts.replace(0), 312);
    assert_eq!(
        root.try_allocate(req.exact()).err(),
        Some(exhausted.with_prior(exhausted.with_prior(exhausted)))
    );
    assert_eq!(oracle.attempts.replace(0), 312);
    // SAFETY: Unique successful allocation from the last candidate.
    unsafe { root.lane(0).expect("lane").release(ptr) };
    assert_eq!(oracle.releases.get(), 2);
    assert_eq!(oracle.mismatches.get(), 0);
}

#[test]
fn resize_keeps_old_owner_on_failure_and_copies_only_mapped_bytes_on_success() {
    let mut bytes = storage();
    let oracle = Oracle::default();
    let hint = Hint::default();
    let root = build(&mut bytes, &oracle, &hint, ProbePolicy::OnlyHome);
    let old = request(8, 2);
    let new = request(32, 32);
    let mut ptr = root
        .try_allocate(old.with_ceiling(32).expect("ceiling"))
        .expect("source");
    assert_eq!(ptr.granted_len(), old.layout().size());
    let sentinel = root
        .lane(2)
        .expect("lane")
        .try_allocate(old.exact())
        .expect("neighbor");
    // SAFETY: Two disjoint live blocks of eight bytes each, uniquely held.
    unsafe {
        ptr.pointer().cast::<[u8; 8]>().write(*b"abcdefgh");
        sentinel.pointer().cast::<[u8; 8]>().write(*b"12345678");
    }
    hint.next.set(1);
    let mappings = [
        ResizeRange {
            source_offset: 4,
            destination_offset: 0,
            len: 4,
        },
        ResizeRange {
            source_offset: 0,
            destination_offset: 12,
            len: 4,
        },
        ResizeRange {
            source_offset: 8,
            destination_offset: 32,
            len: 0,
        },
    ];
    // Malformed mappings are tested at the safe validator, never passed
    // through an unsafe resize API whose contract forbids them.
    for invalid in [
        ResizeRange {
            source_offset: usize::MAX,
            destination_offset: 1,
            len: 1,
        },
        ResizeRange {
            source_offset: 1,
            destination_offset: usize::MAX,
            len: 1,
        },
        ResizeRange {
            source_offset: 0,
            destination_offset: 32,
            len: 1,
        },
    ] {
        assert_eq!(
            validate_resize_ranges(&ptr, new.exact(), &[invalid]),
            Err(AllocError::corrupt_state())
        );
    }
    assert!(
        validate_resize_ranges(
            &ptr,
            new.exact(),
            &[
                ResizeRange {
                    source_offset: 0,
                    destination_offset: 0,
                    len: 3
                },
                ResizeRange {
                    source_offset: 2,
                    destination_offset: 6,
                    len: 2
                },
            ]
        )
        .is_err()
    );
    assert!(
        validate_resize_ranges(
            &ptr,
            new.exact(),
            &[
                ResizeRange {
                    source_offset: 0,
                    destination_offset: 0,
                    len: 3
                },
                ResizeRange {
                    source_offset: 5,
                    destination_offset: 2,
                    len: 2
                },
            ]
        )
        .is_err()
    );
    assert_eq!(hint.calls.get(), 1);
    oracle.errors[1].set(Some(AllocError::quota_exceeded()));
    // SAFETY: The initialized bytes map to valid, disjoint destinations.
    let result = unsafe { root.try_resize(&mut ptr, new.exact(), &mappings) };
    assert_eq!(result, Err(AllocError::quota_exceeded()));
    // SAFETY: Failure left all eight initialized bytes live and unchanged.
    assert_eq!(
        unsafe { ptr.pointer().cast::<[u8; 8]>().read() },
        *b"abcdefgh"
    );
    assert_eq!(oracle.releases.get(), 0);
    oracle.errors[1].set(None);
    // SAFETY: Same live source, mapping and ownership after failure.
    unsafe { root.try_resize(&mut ptr, new.exact(), &mappings) }.expect("migration");
    let dst = ptr;
    assert_eq!(oracle.releases.get(), 1);
    assert_eq!(
        dst.pointer().addr().get(),
        root.window(1).expect("second").start()
    );
    let zeroed = root
        .lane(0)
        .expect("lane")
        .try_allocate_zeroed(old)
        .expect("zero");
    // SAFETY: Read only initialized ranges and release each live block once.
    unsafe {
        assert_eq!(dst.pointer().cast::<[u8; 4]>().read(), *b"efgh");
        assert_eq!(dst.pointer().add(12).cast::<[u8; 4]>().read(), *b"abcd");
        assert_eq!(zeroed.pointer().cast::<[u8; 8]>().read(), [0; 8]);
        assert_eq!(sentinel.pointer().cast::<[u8; 8]>().read(), *b"12345678");
        root.release(dst);
        root.release(sentinel);
        root.release(zeroed);
    }
    assert_eq!(oracle.releases.get(), 1231);
    assert_eq!(oracle.mismatches.get(), 0);
    assert!(oracle.live.iter().all(|slot| slot.get().is_none()));
}
