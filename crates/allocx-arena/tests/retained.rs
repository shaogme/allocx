use core::{
    alloc::Layout,
    cell::Cell,
    mem::{MaybeUninit, forget},
};
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx_arena::{Arena, ArenaResetError, Bump, ScopeOutcome, TailReclaim};
use allocx_buffer::BufferSource;
use allocx_core::{
    AllocError, AllocRequest, Allocate, BlockGuard, BudgetError, Lease, Release, Trim, TrimReport,
};
use allocx_quota::{Book, BudgetLimits};
use allocx_source::{
    BoundedExtentSource, BudgetedExtents, Extent, ExtentOffer, ExtentSource, SourceError,
    SourceOutcome,
};

#[repr(align(65536))]
struct Large([MaybeUninit<u8>; 96 * 1024]);

#[repr(align(128))]
struct Small([MaybeUninit<u8>; 256]);

#[derive(Default)]
struct Events {
    taken: Cell<usize>,
    pending_on_acquire: Cell<usize>,
    held_on_release: Cell<usize>,
}

enum Action {
    Take,
    Fail,
    Unwind(fn() -> !),
}

struct Two<'a> {
    first: BufferSource<'a>,
    second: BufferSource<'a>,
    base: usize,
    events: &'a Events,
    book: &'a Book<1>,
    action: Action,
}

impl<'a> Two<'a> {
    fn new(data: &'a mut Small, events: &'a Events, book: &'a Book<1>, action: Action) -> Self {
        let base = data.0.as_ptr().addr();
        let (first, second) = data.0.split_at_mut(128);
        Self {
            first: BufferSource::new(first),
            second: BufferSource::new(second),
            base,
            events,
            book,
            action,
        }
    }
}

// SAFETY: Two disjoint exclusive buffers. No callbacks borrow either
// buffer. The injected failures all precede the transfer of a lease.
unsafe impl ExtentSource for Two<'_> {
    fn try_acquire(&mut self, request: AllocRequest) -> Result<Extent, SourceError> {
        self.events.taken.set(self.events.taken.get() + 1);
        self.events
            .pending_on_acquire
            .set(self.book.snapshot().retained().pending);
        match self.action {
            Action::Fail => Err(SourceError::Exhausted),
            Action::Unwind(inject) => inject(),
            Action::Take if self.first.is_leased() => self.second.try_acquire(request),
            Action::Take => self.first.try_acquire(request),
        }
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        let source = if extent.base().addr().get() == self.base {
            &mut self.first
        } else {
            &mut self.second
        };
        // SAFETY: The exact extent is returned to its original buffer;
        // the caller has no remaining derived users.
        unsafe { source.release_extent(extent) };
        self.events
            .held_on_release
            .set(self.book.snapshot().retained().held);
    }
}

// SAFETY: No buffer can grant more than 128 bytes. Intentionally use a
// conservative offer to distinguish the admission and settlement events.
unsafe impl BoundedExtentSource for Two<'_> {
    fn max_extent_len(&self, request: AllocRequest) -> Result<usize, SourceError> {
        if request.layout().size() > 128 {
            return Err(SourceError::Unsupported);
        }
        Ok(192)
    }
}

fn request(bytes: usize, align: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(bytes, align).expect("valid layout"))
        .expect("nonzero")
}

#[test]
fn retained_tail_is_charged_before_the_first_arena_lease() {
    let mut bytes = Large([MaybeUninit::uninit(); 96 * 1024]);
    let mut source = BufferSource::new(&mut bytes.0);
    let r = request(65536, 65536);
    let offered = ExtentOffer::prepare(&mut source, r)
        .expect("whole aligned tail")
        .max_len();
    assert_eq!(offered, 98304);
    assert!(!source.is_leased());
    for limit in [65536, 98303, 98304, 98305] {
        let book = Book::<1>::new(BudgetLimits::unlimited().with_retained(limit));
        let metered = BudgetedExtents::new(source, book.bind::<Lease>().expect("lease slot"));
        let metered = match Arena::try_new_in(metered, r, Bump) {
            Err(error) => {
                assert!(limit < offered);
                assert_eq!(error.error(), SourceError::QuotaExceeded);
                assert_eq!(error.alloc_error(), AllocError::quota_exceeded());
                assert_eq!(book.snapshot().retained().peak_charged, 0);
                error.into_source()
            }
            Ok(mut arena) => {
                assert!(limit >= offered);
                assert_eq!(arena.capacity(), offered);
                arena.try_reset().expect("idle");
                assert_eq!(book.snapshot().retained().held, offered);
                let SourceOutcome::Released(s) = arena.try_into_source() else {
                    panic!("idle")
                };
                s
            }
        };
        let SourceOutcome::Released((buffer, _)) = metered.try_into_parts() else {
            panic!("no lease")
        };
        assert!(!buffer.is_leased());
        source = buffer;
        assert_eq!(book.snapshot().retained().charged, 0);
    }
}

#[test]
fn retained_growth_reserves_the_offer_and_releases_only_after_acceptance() {
    for limit in [319, 320, 321] {
        let mut bytes = Small([MaybeUninit::uninit(); 256]);
        let events = Events::default();
        let book = Book::<1>::new(BudgetLimits::unlimited().with_retained(limit));
        let source = Two::new(&mut bytes, &events, &book, Action::Take);
        let metered = BudgetedExtents::new(source, book.bind::<Lease>().expect("lease slot"));
        let mut arena = Arena::<_, _, 2>::try_chunked_in(metered, 7, TailReclaim)
            .ok()
            .expect("valid binding");
        assert_eq!(events.pending_on_acquire.get(), 192);
        assert_eq!(book.snapshot().retained().held, 128);
        assert_eq!(book.snapshot().retained().charged, 128);
        let r = request(128, 8);
        let a = arena.try_allocate(r.exact()).expect("space available");
        let pages = if limit < 320 {
            assert_eq!(
                arena.try_allocate(r.exact()).err(),
                Some(AllocError::quota_exceeded())
            );
            assert_eq!(events.taken.get(), 1);
            1
        } else {
            let b = arena.try_allocate(r.exact()).expect("space available");
            assert_eq!(events.taken.get(), 2);
            assert_eq!(book.snapshot().retained().peak_charged, 320);
            // SAFETY: Exact owner and request for the second tail block.
            unsafe { arena.release(b) };
            2
        };
        // SAFETY: Exact owner and request for the first block.
        unsafe { arena.release(a) };
        arena.try_reset().expect("idle");
        assert_eq!(book.snapshot().retained().held, pages * 128);
        book.stop_admission();
        assert_eq!(arena.try_trim(1), Ok(TrimReport::new(128, 1)));
        assert_eq!(events.held_on_release.get(), pages * 128);
        assert_eq!(book.snapshot().retained().held, (pages - 1) * 128);
        drop(arena);
        assert!(book.is_drained());
    }
}

#[test]
fn retained_no_optimistic_refund_on_scope_abandonment() {
    let mut bytes = Small([MaybeUninit::uninit(); 256]);
    let book = Book::<1>::new(BudgetLimits::unlimited());
    let metered = BudgetedExtents::new(
        BufferSource::new(&mut bytes.0),
        book.bind::<Lease>().expect("lease slot"),
    );
    let mut arena = Arena::try_new_in(metered, request(16, 8), Bump)
        .ok()
        .expect("valid binding");
    let outcome = arena.try_scope(|scope| {
        forget(BlockGuard::try_new(scope, request(16, 8)).expect("frame block"));
    });
    assert_eq!(outcome, Ok(ScopeOutcome::OutstandingAllocations(())));
    assert_eq!(
        arena.try_reset(),
        Err(ArenaResetError::OutstandingAllocations)
    );
    assert_eq!(arena.try_trim(usize::MAX), Ok(TrimReport::default()));
    drop(arena);
    assert_eq!(book.snapshot().retained().held, 256);
    assert_eq!(
        book.bind::<Lease>().expect_err("debt prevents slot reuse"),
        BudgetError::MetadataExhausted
    );
}

#[test]
fn retained_definite_failure_and_uncertain_unwind_have_different_debts() {
    let mut bytes = Small([MaybeUninit::uninit(); 256]);
    let events = Events::default();
    let book = Book::<1>::new(BudgetLimits::unlimited());
    let port = book.bind::<Lease>().expect("lease slot");
    let r = request(128, 8);
    {
        let source = Two::new(&mut bytes, &events, &book, Action::Fail);
        let mut wrapper = BudgetedExtents::new(source, &port);
        assert_eq!(wrapper.try_acquire(r).err(), Some(SourceError::Exhausted));
    }
    assert_eq!(book.snapshot().retained().charged, 0);
    let source = Two::new(
        &mut bytes,
        &events,
        &book,
        Action::Unwind(|| panic!("before grant")),
    );
    let mut wrapper = BudgetedExtents::new(source, port);
    assert!(catch_unwind(AssertUnwindSafe(|| wrapper.try_acquire(r))).is_err());
    let snapshot = book.snapshot().retained();
    assert_eq!(snapshot.pending, 0);
    assert_eq!(snapshot.held, 0);
    assert_eq!(snapshot.uncertain, 192);
    assert_eq!(snapshot.charged, 192);
}
