//! Immutable size and alignment routing over explicitly borrowed allocation backends.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

pub use allocx_core::InspectableRelease;

use core::{
    error::Error,
    fmt::{self, Debug, Display, Formatter},
};

use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput,
    LiveBlock, MemoryStats, Release, ResizeRange, replace_via_copy,
};

/// An allocation backend and the requests it can serve.
pub struct SizeClass<'a, A: Release + ?Sized = dyn Release> {
    /// The usable bytes provided by this class.
    pub slot_size: usize,
    /// The alignment guaranteed for every allocation in this class.
    pub slot_align: usize,
    /// The backend that owns allocations routed to this class.
    pub allocator: &'a mut A,
}

/// A size class table configuration error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ClassTableError {
    /// A class has no usable bytes.
    InvalidSize,
    /// A class alignment is not a non-zero power of two.
    InvalidAlignment,
    /// The class table is not strictly ordered by size and then alignment.
    UnsortedOrDuplicate,
}

impl Display for ClassTableError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSize => formatter.write_str("size class must provide non-zero bytes"),
            Self::InvalidAlignment => {
                formatter.write_str("size class alignment must be a power of two")
            }
            Self::UnsortedOrDuplicate => {
                formatter.write_str("size classes must be strictly ordered by size and alignment")
            }
        }
    }
}

impl Error for ClassTableError {}

/// An immutable size and alignment class table with an explicit large-object backend.
pub struct SizeClasses<'a, const N: usize, A: Release + ?Sized = dyn Release> {
    classes: [SizeClass<'a, A>; N],
    large: &'a mut A,
}

impl<'a, const N: usize, A: Release + ?Sized> SizeClasses<'a, N, A> {
    /// Validates a strictly ordered class table and stores its large-object backend.
    ///
    /// # Safety
    /// Disjointness covers full accessible spans, including grants if enabled.
    /// If this returns `Ok`, every pair of simultaneously live allocations returned by any class
    /// backend or the large-object backend must cover disjoint byte ranges. This includes the old
    /// and replacement blocks that coexist during a moving resize.
    pub unsafe fn try_new(
        classes: [SizeClass<'a, A>; N],
        large: &'a mut A,
    ) -> Result<Self, ClassTableError> {
        let mut previous_key = None;
        for class in &classes {
            if class.slot_size == 0 {
                return Err(ClassTableError::InvalidSize);
            }
            if !class.slot_align.is_power_of_two() {
                return Err(ClassTableError::InvalidAlignment);
            }
            let key = (class.slot_size, class.slot_align);
            if let Some(previous) = previous_key
                && previous >= key
            {
                return Err(ClassTableError::UnsortedOrDuplicate);
            }
            previous_key = Some(key);
        }
        Ok(Self { classes, large })
    }

    fn class_for(&self, request: AllocRequest) -> Option<usize> {
        let layout = request.layout();
        self.classes.iter().position(|class| {
            layout.size() <= class.slot_size && layout.align() <= class.slot_align
        })
    }

    fn backend(&self, request: AllocRequest) -> &A {
        self.at(self.class_for(request))
    }

    // Compare immutable table positions, not addresses of possibly zero-sized handles.
    fn at(&self, index: Option<usize>) -> &A {
        match index {
            Some(index) => &*self.classes[index].allocator,
            None => &*self.large,
        }
    }
}

impl<const N: usize, A: Release + Inspect + ?Sized> Inspect for SizeClasses<'_, N, A> {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let Some(router) = output.push_node(
            "allocx-classes::SizeClasses",
            None,
            parent,
            MemoryStats::default(),
        ) else {
            return;
        };
        for (index, class) in self.classes.iter().enumerate() {
            let Some(class_node) = output.push_node(
                "allocx-classes::class",
                Some(index),
                Some(router),
                MemoryStats::default(),
            ) else {
                return;
            };
            class.allocator.inspect(output, Some(class_node));
        }
        if let Some(large_node) = output.push_node(
            "allocx-classes::large",
            Some(N),
            Some(router),
            MemoryStats::default(),
        ) {
            self.large.inspect(output, Some(large_node));
        }
    }
}

// SAFETY: Both retirement and allocation use the exact request's route;
// presence of optional bytes cannot select another backend.
unsafe impl<const N: usize, A: Release + ?Sized> Allocate for SizeClasses<'_, N, A> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        // SAFETY: Forward all grant obligations without transforming the record.
        self.backend(goal.request()).try_allocate(goal)
    }
}

// SAFETY: The original endpoint consumes the same unique record for
// every operation, independently of whether excess was issued.
unsafe impl<const N: usize, A: Release + ?Sized> Release for SizeClasses<'_, N, A> {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: The exact request reproduces the original immutable route.
        unsafe { self.backend(current.request()).release(current) };
    }

    unsafe fn try_resize(
        &self,
        current: &mut LiveBlock,
        goal: AllocGoal,
        ranges: &[ResizeRange],
    ) -> Result<(), AllocError> {
        let previous = self.class_for(current.request());
        if previous == self.class_for(goal.request()) {
            // SAFETY: Same backend, same unique record, unchanged mapping.
            unsafe { self.at(previous).try_resize(current, goal, ranges) }
        } else {
            // SAFETY: Replace through the complete route, then retire by R.
            unsafe { replace_via_copy(self, current, goal, ranges) }
        }
    }
}
