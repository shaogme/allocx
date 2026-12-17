//! The mode selects only a ceiling. There is exactly one storage protocol.
use crate::{AllocGoal, AllocRequest, LiveBlock, Release, ReserveError, ResizeRange};
use core::{alloc::Layout, marker::PhantomData, mem::size_of, ptr::NonNull};

/// Always ask for the exact layout.
pub enum Exact {}

/// Accept authorized excess on geometric growth or an explicit ceiling.
pub enum Granted {}

pub trait Selection {
    fn select(goal: AllocGoal) -> AllocGoal;
}

/// Sealed choice of goal policy, never a different issuer or release operation.
pub trait Mode<A: Release>: Selection {}

impl Selection for Exact {
    fn select(goal: AllocGoal) -> AllocGoal {
        goal.request().exact()
    }
}

impl Selection for Granted {
    fn select(goal: AllocGoal) -> AllocGoal {
        goal
    }
}

impl<A: Release> Mode<A> for Exact {}

impl<A: Release> Mode<A> for Granted {}

pub(super) struct Storage<T, A: Release, M: Mode<A>> {
    live: Option<LiveBlock>,
    allocator: A,
    marker: PhantomData<(T, M)>,
}

// SAFETY: The original endpoint and every live value move with this record.
// Both sealed modes carry no thread-affine state.
unsafe impl<T: Send, A: Release + Send, M: Mode<A>> Send for Storage<T, A, M> {}

// SAFETY: Shared views can only borrow the endpoint and initialized elements.
unsafe impl<T: Sync, A: Release + Sync, M: Mode<A>> Sync for Storage<T, A, M> {}

impl<T, A: Release, M: Mode<A>> Storage<T, A, M> {
    pub(super) fn new(allocator: A) -> Self {
        Self {
            live: None,
            allocator,
            marker: PhantomData,
        }
    }

    fn goal(capacity: usize, ceiling: Option<usize>) -> Result<AllocGoal, ReserveError> {
        let layout = Layout::array::<T>(capacity).map_err(|_| ReserveError::CapacityOverflow)?;
        let request = AllocRequest::try_new(layout).map_err(|_| ReserveError::CapacityOverflow)?;
        AllocGoal::try_new(request, ceiling.unwrap_or(layout.size()))
            .map(M::select)
            .map_err(|_| ReserveError::CapacityOverflow)
    }

    #[inline(always)]
    pub(super) fn try_with_capacity_recovering_allocator(
        capacity: usize,
        allocator: A,
    ) -> Result<Self, (ReserveError, A)> {
        if capacity == 0 || size_of::<T>() == 0 {
            return Ok(Self::new(allocator));
        }
        let goal = match Self::goal(capacity, Some(isize::MAX as usize)) {
            Ok(goal) => goal,
            Err(e) => return Err((e, allocator)),
        };
        // Immediately put the receipt beside its issuing handle.
        match allocator.try_allocate(goal) {
            Ok(live) => Ok(Self {
                live: Some(live),
                allocator,
                marker: PhantomData,
            }),
            Err(e) => Err((e.into(), allocator)),
        }
    }

    #[inline(always)]
    pub(super) const fn capacity(&self) -> usize {
        if size_of::<T>() == 0 {
            usize::MAX
        } else {
            self.granted_len() / size_of::<T>()
        }
    }

    #[inline(always)]
    pub(super) const fn granted_len(&self) -> usize {
        match &self.live {
            Some(record) => record.granted_len(),
            None => 0,
        }
    }

    pub(super) const fn request(&self) -> Option<AllocRequest> {
        match &self.live {
            Some(record) => Some(record.request()),
            None => None,
        }
    }

    pub(super) const fn allocator(&self) -> &A {
        &self.allocator
    }

    /// Base for a write immediately after the initialized prefix. Resolving
    /// the ticket once keeps the capacity check and pointer projection together.
    #[inline(always)]
    pub(super) fn append_base(&mut self, initialized: usize) -> Option<NonNull<T>> {
        if size_of::<T>() == 0 {
            return (initialized < usize::MAX).then(NonNull::dangling);
        }
        let live = self.live.as_ref()?;
        // Compute capacity only from the ticket (constant between
        // growths). A partially granted final element is never writable.
        (initialized < live.granted_len() / size_of::<T>()).then(|| live.pointer().cast())
    }

    pub(super) fn as_ptr(&self) -> *const T {
        self.base().as_ptr()
    }

    #[inline(always)]
    pub(super) fn as_mut_ptr(&mut self) -> *mut T {
        self.base().as_ptr()
    }

    #[inline(always)]
    fn base(&self) -> NonNull<T> {
        match &self.live {
            Some(record) => record.pointer().cast(),
            None => NonNull::dangling(),
        }
    }

    // The caller owns exactly 0..initialized, with no outstanding borrows.
    pub(super) unsafe fn try_set_capacity(
        &mut self,
        capacity: usize,
        initialized: usize,
        ceiling: Option<usize>,
    ) -> Result<(), ReserveError> {
        if capacity < initialized || initialized > self.capacity() {
            return Err(ReserveError::CapacityOverflow);
        }
        if size_of::<T>() == 0 {
            return Ok(());
        }
        if capacity == 0 {
            self.retire();
            return Ok(());
        }
        let goal = Self::goal(capacity, ceiling)?;
        match &mut self.live {
            None => {
                // The receipt and handle remain together in this storage.
                self.live = Some(self.allocator.try_allocate(goal)?);
            }
            Some(old) => {
                if old.request() == goal.request() && old.granted_len() <= goal.ceiling() {
                    return Ok(());
                }
                let len = initialized
                    .checked_mul(size_of::<T>())
                    .ok_or(ReserveError::CapacityOverflow)?;
                let ranges = [ResizeRange {
                    source_offset: 0,
                    destination_offset: 0,
                    len,
                }];
                // SAFETY: All live elements fit the new request and the old
                // authorized range, even when len exceeds the old request.
                unsafe { self.allocator.try_resize(old, goal, &ranges)? };
            }
        }
        Ok(())
    }

    #[inline(always)]
    fn retire(&mut self) {
        if let Some(old) = self.live.take() {
            // SAFETY: Value owners retire their ranges before storage is
            // returned (remaining values may leak if a destructor unwinds).
            unsafe { self.allocator.release(old) };
        }
    }
}

impl<T, A: Release, M: Mode<A>> Drop for Storage<T, A, M> {
    fn drop(&mut self) {
        self.retire();
    }
}
