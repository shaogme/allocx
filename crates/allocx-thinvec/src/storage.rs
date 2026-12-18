//! The current ticket resides inside its own allocation *only while idle*.
//! All allocator calls receive a ticket located outside that allocation.
use core::{
    alloc::Layout,
    marker::PhantomData,
    mem::{align_of, size_of, take},
    ptr::{self, NonNull},
};

use allocx_core::{
    AllocGoal, AllocRequest, LiveBlock, LiveSlot, Release, ReserveError, ResizeRange,
};

#[repr(C)]
struct Header {
    len: usize,
    ticket: LiveSlot,
}

union Word {
    header: Option<NonNull<Header>>,
    count: usize,
}

pub(super) struct Storage<T> {
    state: Word,
    owns: PhantomData<T>,
}

// Checked on every compiled target, not inferred from the native layout.
const _: () = assert!(size_of::<Storage<u8>>() == size_of::<usize>());
const _: () = assert!(size_of::<Storage<()>>() == size_of::<usize>());

// Owns a ticket in an ordinary stack slot, not in the storage being resized.
// Both normal and unwinding exits republish the record the endpoint left there.
struct Reinstall<'a, T> {
    owner: &'a mut Storage<T>,
    current: LiveSlot,
    len: usize,
}

pub(super) struct Retirement<'a, A: Release> {
    current: LiveSlot,
    allocator: &'a A,
}

impl<T> Storage<T> {
    const OFFSET: usize = size_of::<Header>().next_multiple_of(align_of::<T>());

    pub(super) const fn empty() -> Self {
        let state = if size_of::<T>() == 0 {
            Word { count: 0 }
        } else {
            Word { header: None }
        };
        Self {
            state,
            owns: PhantomData,
        }
    }

    #[inline]
    fn header(&self) -> Option<NonNull<Header>> {
        if size_of::<T>() == 0 {
            None
        } else {
            // SAFETY: The type T selects the union field for its entire lifetime.
            unsafe { self.state.header }
        }
    }

    pub(super) fn len(&self) -> usize {
        if size_of::<T>() == 0 {
            // SAFETY: Only count is ever used for ZSTs.
            unsafe { self.state.count }
        } else {
            self.header().map_or(0, |p| {
                // SAFETY: Published header; read only this field, never widen a reference.
                unsafe { (*p.as_ptr()).len }
            })
        }
    }

    /// Caller preserves initialization/ownership of the indicated prefix.
    pub(super) unsafe fn set_len(&mut self, len: usize) {
        if size_of::<T>() == 0 {
            self.state.count = len;
        } else if let Some(p) = self.header() {
            // SAFETY: The owner is exclusive and the header is live.
            unsafe { (*p.as_ptr()).len = len };
        } else {
            debug_assert_eq!(len, 0);
        }
    }

    #[inline]
    pub(super) fn data(&self) -> NonNull<T> {
        self.header().map_or_else(NonNull::dangling, |p| {
            // SAFETY: The *original full-allocation pointer*, not a reference to
            // Header, reaches the aligned payload. All allocated blocks have >=1 slot.
            unsafe { p.cast::<u8>().add(Self::OFFSET).cast() }
        })
    }

    #[inline]
    pub(super) fn ticket(&self) -> Option<&LiveBlock> {
        let p = self.header()?;
        // SAFETY: An immutable borrow of the owner freezes the ticket in this header.
        unsafe { (*p.as_ptr()).ticket.as_record() }
    }

    pub(super) fn maximum() -> usize {
        if size_of::<T>() == 0 {
            return usize::MAX;
        }
        let align = align_of::<Header>().max(align_of::<T>());
        let rounded = (isize::MAX as usize) & !(align - 1);
        rounded.saturating_sub(Self::OFFSET) / size_of::<T>()
    }

    pub(super) fn slots(bytes: usize) -> usize {
        if size_of::<T>() == 0 {
            return usize::MAX;
        }
        (bytes.saturating_sub(Self::OFFSET) / size_of::<T>()).min(Self::maximum())
    }

    pub(super) fn request(slots: usize) -> Result<AllocRequest, ReserveError> {
        let array = Layout::array::<T>(slots).map_err(|_| ReserveError::CapacityOverflow)?;
        let (layout, _) = Layout::new::<Header>()
            .extend(array)
            .map_err(|_| ReserveError::CapacityOverflow)?;
        // Intentionally not pad_to_align: the exact request ends at the last requested slot.
        AllocRequest::try_new(layout).map_err(|_| ReserveError::CapacityOverflow)
    }

    /// Takes the only ticket away BEFORE a call into the allocator. The header
    /// location itself is no longer reachable from this Storage afterwards.
    fn take_ticket(&mut self) -> LiveSlot {
        let head = self.header();
        *self = Self::empty();
        match head {
            Some(p) => {
                // SAFETY: Unique owner, old initialized header. Leave no second ticket.
                unsafe { take(&mut (*p.as_ptr()).ticket) }
            }
            None => LiveSlot::new(),
        }
    }

    pub(super) fn retire<'a, A: Release>(&mut self, allocator: &'a A) -> Retirement<'a, A> {
        Retirement {
            current: self.take_ticket(),
            allocator,
        }
    }

    fn install(&mut self, current: LiveSlot, len: usize) {
        // SAFETY: Private callers exclusively own a live ticket; both allocation and
        // successful resize preserve alignment/size for Header. No unwind after commit.
        let p = unsafe { current.pointer().unwrap_unchecked() }.cast::<Header>();
        // SAFETY: Header is unmapped by resize; on rollback it contains only a *vacant*
        // LiveSlot. No references into the old allocation survive the endpoint call.
        unsafe {
            ptr::write(
                p.as_ptr(),
                Header {
                    len,
                    ticket: current,
                },
            )
        };
        self.state.header = Some(p);
    }

    pub(super) fn resize<A: Release>(
        &mut self,
        allocator: &A,
        goal: AllocGoal,
    ) -> Result<(), ReserveError> {
        if self.header().is_none() {
            let mut current = LiveSlot::new();
            current.try_allocate_with(allocator, goal)?;
            self.install(current, 0);
            return Ok(());
        }
        let len = self.len();
        let ranges = [ResizeRange {
            source_offset: Self::OFFSET,
            destination_offset: Self::OFFSET,
            len: len * size_of::<T>(),
        }];
        let current = self.take_ticket();
        let mut guard = Reinstall {
            owner: self,
            current,
            len,
        };
        // SAFETY: All non-ZST live elements form this aligned contiguous range.
        // The old grant covers it, the new *request* covers it, and the old
        // Header is intentionally not mapped. The exclusive ticket is outside
        // storage, so neither relocation nor retirement invalidates this argument.
        let record = unsafe { guard.current.as_record_mut().unwrap_unchecked() };
        unsafe { allocator.try_resize(record, goal, &ranges) }.map_err(Into::into)
    }
}

impl<T> Drop for Reinstall<'_, T> {
    fn drop(&mut self) {
        self.owner.install(take(&mut self.current), self.len);
    }
}

impl<A: Release> Drop for Retirement<'_, A> {
    fn drop(&mut self) {
        if !self.current.is_empty() {
            // SAFETY: Exact ticket from this A, removed before element destruction.
            // No live accessible values remain; our slot is in independent storage.
            unsafe { self.allocator.release_from(&mut self.current) };
        }
    }
}

#[test]
fn combined_geometry_stops_before_alignment_round_up_overflow() {
    fn check<T>() {
        let slots = Storage::<T>::maximum();
        let request = Storage::<T>::request(slots).expect("maximum must have a valid Layout");
        let bytes = request.layout().size();
        assert_eq!(Storage::<T>::slots(bytes), slots);
        assert!(Storage::<T>::request(slots + 1).is_err());
        assert_eq!(
            bytes - slots * size_of::<T>(),
            size_of::<Header>().next_multiple_of(align_of::<T>())
        );
    }
    #[repr(align(128))]
    struct High([u8; 5]);
    check::<[u8; 3]>();
    check::<High>();
    assert_eq!(High([0; 5]).0[0], 0);
}

#[test]
fn zero_sized_live_count_reaches_full_usize_range() {
    let mut z = Storage::<()>::empty();
    // SAFETY: Every unit value is initialized without storage, has no destructor,
    // and this synthetic owner claims no external identities. We need not form a slice.
    unsafe { z.set_len(usize::MAX - 1) };
    assert_eq!(z.len().checked_add(1), Some(usize::MAX));
    unsafe { z.set_len(usize::MAX) };
    assert_eq!(z.len().checked_add(1), None);
    assert!(z.ticket().is_none());
}
