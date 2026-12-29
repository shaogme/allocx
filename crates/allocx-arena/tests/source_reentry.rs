use allocx_arena::{Arena, ScopeOutcome, TailReclaim};
use allocx_buffer::BufferSource;
use allocx_core::{
    AllocError, AllocRequest, Allocate, BackendDomain, LiveSlot, Release, ResizeRange, Trim,
    TrimReport,
};
use allocx_source::{Extent, ExtentSource, SourceError};
use core::{alloc::Layout, cell::Cell, mem::MaybeUninit, ptr::NonNull};
use std::panic::{AssertUnwindSafe, catch_unwind};

struct Callback {
    data: NonNull<()>,
    call: unsafe fn(NonNull<()>),
}

struct Hooks(Cell<Option<Callback>>);

struct Clear<'a>(&'a Hooks);

impl Drop for Clear<'_> {
    fn drop(&mut self) {
        self.0.0.set(None);
    }
}

impl Hooks {
    fn during<F: Fn(), R>(&self, f: F, operation: impl FnOnce() -> R) -> R {
        unsafe fn invoke<F: Fn()>(data: NonNull<()>) {
            // SAFETY: during installs this trampoline for exactly &f and
            // clears the slot before f is dropped even during unwinding.
            let callback = unsafe { data.cast::<F>().as_ref() };
            callback();
        }
        let _guard = Clear(self);
        self.0.set(Some(Callback {
            data: NonNull::from(&f).cast(),
            call: invoke::<F>,
        }));
        operation()
    }

    fn fire(&self) {
        if let Some(callback) = self.0.take() {
            // SAFETY: Only during installs a hook; the synchronous source
            // consumes it once while the closure and its frame are live.
            unsafe { (callback.call)(callback.data) };
        }
    }
}

#[repr(align(128))]
struct Region([MaybeUninit<u8>; 256]);

struct Reentrant<'a> {
    first: BufferSource<'a>,
    second: BufferSource<'a>,
    base: usize,
    hooks: &'a Hooks,
    returns: &'a Cell<usize>,
    fail: bool,
}

// SAFETY: Two disjoint single-use leases. A callback can release blocks,
// never detach any lease while this source is borrowed.
unsafe impl ExtentSource for Reentrant<'_> {
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError> {
        if !self.first.is_leased() {
            return self.first.try_acquire(request);
        }
        self.hooks.fire();
        if self.fail {
            return Err(SourceError::Backend {
                domain: BackendDomain::posix_errno(),
                code: 5,
            });
        }
        self.second.try_acquire(request)
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        let original = if extent.base().addr().get() < self.base + 128 {
            &mut self.first
        } else {
            &mut self.second
        };
        // SAFETY: The numeric address selects the original issuing source.
        unsafe { original.release_extent(extent) };
        self.returns.set(self.returns.get() + 1);
    }
}

fn request(bytes: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(bytes, 8).expect("layout")).expect("size")
}

#[test]
fn live_slots_keep_root_and_frame_counts_across_source_unwind() {
    let mut region = Region([MaybeUninit::uninit(); 256]);
    let base = region.0.as_ptr().addr();
    let (a, b) = region.0.split_at_mut(128);
    let hooks = Hooks(Cell::new(None));
    let returns = Cell::new(0);
    let source = Reentrant {
        first: BufferSource::new(a),
        second: BufferSource::new(b),
        base,
        hooks: &hooks,
        returns: &returns,
        fail: false,
    };
    let mut arena = Arena::<_, _, 2>::try_chunked_in(source, 7, TailReclaim)
        .ok()
        .expect("arena");
    let mut root = LiveSlot::new();
    root.try_allocate_with(&arena, request(16).exact())
        .expect("root prefix");
    let outcome = arena.try_scope(|scope| {
        let mut tail = LiveSlot::new();
        tail.try_allocate_with(scope, request(112).with_ceiling(128).expect("bounded"))
            .expect("fill the rest of first chunk");
        assert_eq!(tail.as_record().expect("frame receipt").granted_len(), 112);
        let pointer = tail.pointer().expect("live tail");
        let mut pending = LiveSlot::new();
        assert!(
            catch_unwind(AssertUnwindSafe(|| hooks.during(
                || panic!("before acquiring another chunk"),
                || pending.try_allocate_with(scope, request(8).exact()),
            )))
            .is_err()
        );
        assert!(pending.is_empty());
        assert_eq!(tail.pointer(), Some(pointer));
        assert_eq!(returns.get(), 0);
        let retained = ResizeRange {
            source_offset: 0,
            destination_offset: 0,
            len: 1,
        };
        // SAFETY: Each record is paired with the scope that issued it.
        // This resize preserves the one initialized byte and stays in place.
        unsafe {
            pointer.write(21);
            let record = tail.as_record_mut().expect("original frame owner");
            scope
                .try_resize(record, request(104).exact(), &[retained])
                .expect("resize tail after unwind");
            assert_eq!(record.pointer(), pointer);
            assert_eq!(record.request(), request(104));
            assert_eq!(record.pointer().read(), 21);
            pending
                .try_allocate_with(scope, request(8).exact())
                .expect("reuse the vacant slot");
            scope.release_from(&mut pending);
            scope.release_from(&mut tail);
        }
        assert!(tail.is_empty());
    });
    assert_eq!(outcome, Ok(ScopeOutcome::Rewound(())));
    assert_eq!((arena.used(), arena.live_blocks()), (16, 1));
    assert_eq!(arena.chunk_count(), 1);
    // SAFETY: The root allocation has no references and never changed domains.
    unsafe { arena.release_from(&mut root) };
    assert!(root.is_empty());
    assert_eq!(arena.live_blocks(), 0);
}

#[test]
fn a_source_callback_can_free_its_tail_but_not_resize_or_open_a_frame() {
    for fail in [false, true] {
        let mut region = Region([MaybeUninit::uninit(); 256]);
        let base = region.0.as_ptr().addr();
        let (a, b) = region.0.split_at_mut(128);
        let hooks = Hooks(Cell::new(None));
        let returns = Cell::new(0);
        let source = Reentrant {
            first: BufferSource::new(a),
            second: BufferSource::new(b),
            base,
            hooks: &hooks,
            returns: &returns,
            fail,
        };
        let mut arena = Arena::<_, _, 2>::try_chunked_in(source, 7, TailReclaim)
            .ok()
            .expect("arena");
        let outcome = arena.try_scope(|frame| {
            let prefix = frame.try_allocate(request(32).exact()).expect("prefix");
            let last = frame.try_allocate(request(80).exact()).expect("tail");
            let before = last.pointer();
            let last = Cell::new(Some(last));
            let result = hooks.during(
                || {
                    assert_eq!(
                        frame.try_allocate(request(1).exact()).err(),
                        Some(AllocError::would_block())
                    );
                    assert_eq!(frame.try_scope(|_| {}), Err(AllocError::would_block()));
                    // SAFETY: The independent owner is not being resized by
                    // the outer allocation. Reentrancy rejects even a shrink.
                    let mut last = last.take().expect("one reentry");
                    unsafe {
                        assert_eq!(
                            frame.try_resize(&mut last, request(8).exact(), &[]),
                            Err(AllocError::would_block())
                        );
                        assert_eq!(
                            frame.try_resize(&mut last, request(129).exact(), &[]),
                            Err(AllocError::would_block())
                        );
                        frame.release(last);
                    }
                },
                || frame.try_allocate(request(64).exact()),
            );
            let mut fresh = if fail {
                assert_eq!(
                    result.err(),
                    Some(AllocError::backend(BackendDomain::posix_errno(), 5))
                );
                assert_eq!(returns.get(), 0);
                frame
                    .try_allocate(request(64).exact())
                    .expect("callback release not undone")
            } else {
                assert_eq!(returns.get(), 1);
                result.expect("spurious second lease was returned")
            };
            assert_eq!(fresh.pointer(), before);
            // SAFETY: No previous references survive the callback. Reusing
            // the address is valid only through the fresh owner.
            unsafe {
                frame.release(prefix);
                frame
                    .try_resize(&mut fresh, request(96).exact(), &[])
                    .expect("new tail");
                assert_eq!(fresh.pointer(), before);
                frame.release(fresh);
            }
        });
        assert_eq!(outcome, Ok(ScopeOutcome::Rewound(())));
        assert_eq!((arena.used(), arena.live_blocks()), (0, 0));
        assert_eq!(arena.chunk_count(), 1);
        assert_eq!(arena.try_trim(1), Ok(TrimReport::new(128, 1)));
        assert_eq!(returns.get(), if fail { 1 } else { 2 });
    }
}
