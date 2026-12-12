//! Immutable size and alignment routing over explicitly borrowed allocation backends.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::{
    error::Error,
    fmt::{self, Debug, Display, Formatter},
    ptr::{self, NonNull},
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput, MemoryStats,
    Release, ResizeRange,
};

/// A release backend that can contribute a subtree to a size-class inspection.
pub trait InspectableRelease: Release + Inspect {}

impl<A: Release + Inspect + ?Sized> InspectableRelease for A {}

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

    fn class_for(&self, request: AllocRequest) -> Option<&SizeClass<'a, A>> {
        let layout = request.layout();
        self.classes
            .iter()
            .find(|class| layout.size() <= class.slot_size && layout.align() <= class.slot_align)
    }

    fn backend(&self, request: AllocRequest) -> &A {
        match self.class_for(request) {
            Some(class) => &*class.allocator,
            None => &*self.large,
        }
    }
}

// SAFETY: Every request is routed to one stable backend, which provides the allocation
// postconditions. The unsafe constructor requires all configured backend allocations to be
// mutually non-overlapping while live.
unsafe impl<const N: usize, A: Release + ?Sized> Allocate for SizeClasses<'_, N, A> {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.backend(request).try_allocate(request)
    }
}

// SAFETY: The request-only route is deterministic, so the original request selects the backend
// that created the pointer and forwards the exact pointer/request pair unchanged.
unsafe impl<const N: usize, A: Release + ?Sized> Release for SizeClasses<'_, N, A> {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The caller guarantees this block was returned by this table for this request.
        unsafe { self.backend(request).release(pointer, request) };
    }

    unsafe fn try_resize(
        &self,
        pointer: NonNull<u8>,
        old: AllocRequest,
        new: AllocRequest,
        ranges: &[ResizeRange],
    ) -> Result<NonNull<u8>, AllocError> {
        let old_backend = self.backend(old);
        let new_backend = self.backend(new);
        if !ptr::eq(old_backend, new_backend) {
            // SAFETY: The wrapper helper routes replacement allocation and old release by request.
            return unsafe { self.try_resize_via_allocate_copy_release(pointer, old, new, ranges) };
        }
        // SAFETY: The same backend owns the old block and receives the complete range mapping.
        unsafe { old_backend.try_resize(pointer, old, new, ranges) }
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
