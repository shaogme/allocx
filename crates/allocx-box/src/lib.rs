//! An allocator-aware, exclusively owned pointer for sized values.
//! Construction requires an explicit allocator handle and reports allocation failure fallibly.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

pub use allocx_core::{BuildError as BoxAllocError, BuildParts as BoxAllocParts};

use core::{
    mem::MaybeUninit,
    ops::{Deref, DerefMut},
    ptr::{self, NonNull},
};

use allocx_core::{
    AllocatorAware, InitGuard, RawBuffer, Release, ReserveError, TryClone, TryCloneIn, TryNewIn,
};

/// An exclusively owned value allocated in an explicit allocator domain.
pub struct Box<T, A: Release> {
    raw: RawBuffer<MaybeUninit<T>, A>,
    initialized: bool,
}

impl<T, A: Release> AllocatorAware for Box<T, A> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<T: Clone, A: Release> TryCloneIn for Box<T, A> {
    type Cloned<B: Release> = Box<T, B>;

    fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Self::Cloned<B>, ReserveError> {
        self.clone_storage_in(allocator)
    }
}

impl<T: Clone, A: Release + Clone> TryClone for Box<T, A> {
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        <Self as TryCloneIn>::try_clone_in(self, self.allocator().clone())
    }
}

impl<T, A: Release> TryNewIn<T, A> for Box<T, A> {
    fn try_new_in(value: T, allocator: A) -> Result<Self, BoxAllocError<T, A>> {
        Self::try_new_in(value, allocator)
    }
}

impl<T, A: Release> Box<T, A> {
    /// Allocates one slot and moves `value` into it, preserving both inputs on failure.
    pub fn try_new_in(value: T, allocator: A) -> Result<Self, BoxAllocError<T, A>> {
        let mut raw = match RawBuffer::<MaybeUninit<T>, A>::try_with_capacity_recovering_allocator(
            1, allocator,
        ) {
            Ok(raw) => raw,
            Err((error, allocator)) => {
                return Err(BoxAllocError::new(error, value, allocator));
            }
        };
        let pointer = raw.as_mut_ptr().cast::<T>();
        // SAFETY: The raw buffer owns one aligned slot for `T`; writing moves the complete value
        // into that slot without invoking user code (C1–C3, C7, C11).
        unsafe { pointer.write(value) };
        Ok(Self {
            raw,
            initialized: true,
        })
    }

    /// Returns the allocator handle for this box's allocation domain.
    pub const fn allocator(&self) -> &A {
        self.raw.allocator()
    }

    /// Returns a shared reference to the owned value.
    pub fn get(&self) -> &T {
        // SAFETY: Construction initializes the slot before setting `initialized`; the shared
        // borrow prevents mutation or release while the returned reference is live (C2–C3, C7).
        unsafe { &*self.raw.as_ptr().cast::<T>() }
    }

    /// Returns an exclusive reference to the owned value.
    pub fn get_mut(&mut self) -> &mut T {
        // SAFETY: The exclusive box borrow prevents all competing access, and the slot remains
        // initialized and live for the duration of the returned borrow (C2–C3, C7).
        unsafe { &mut *self.raw.as_mut_ptr().cast::<T>() }
    }

    /// Moves the value out and releases its storage without running the value's destructor.
    pub fn into_inner(mut self) -> T {
        let value_pointer = self.raw.as_mut_ptr().cast::<T>();
        // SAFETY: This box uniquely owns the initialized slot, and reading transfers that value
        // to the caller without ending its lifetime (C2–C3, C7, C11).
        let value = unsafe { value_pointer.read() };
        self.initialized = false;
        drop(self);
        value
    }

    /// Clones the value into the supplied allocator domain.
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Box<T, B>, ReserveError>
    where
        T: Clone,
    {
        <Self as TryCloneIn>::try_clone_in(self, allocator)
    }

    fn clone_storage_in<B: Release>(&self, allocator: B) -> Result<Box<T, B>, ReserveError>
    where
        T: Clone,
    {
        let mut raw = RawBuffer::<MaybeUninit<T>, B>::try_with_capacity(1, allocator)?;
        // SAFETY: RawBuffer supplies one writable, aligned slot, including an aligned dangling
        // pointer for ZSTs; the guard owns each cloned value until the Box takes ownership (C1–C3,
        // C7, C11).
        let pointer = unsafe { NonNull::new_unchecked(raw.as_mut_ptr().cast::<T>()) };
        let mut guard = unsafe { InitGuard::new(pointer, 1) };
        if let Err(value) = guard.try_push(self.get().clone()) {
            drop(value);
            return Err(ReserveError::CapacityOverflow);
        }
        let initialized = guard.disarm();
        Ok(Box {
            raw,
            initialized: initialized == 1,
        })
    }

    /// Deep-clones the payload into a cloned allocator handle's domain.
    pub fn try_clone(&self) -> Result<Self, ReserveError>
    where
        T: Clone,
        A: Clone,
    {
        <Self as TryClone>::try_clone(self)
    }
}

impl<T, A: Release> Drop for Box<T, A> {
    fn drop(&mut self) {
        if self.initialized {
            self.initialized = false;
            // SAFETY: The box uniquely owns the initialized value. Clearing the flag before
            // invoking user Drop prevents a second destructor attempt during unwind (C3, C5–C7).
            unsafe { ptr::drop_in_place(self.raw.as_mut_ptr().cast::<T>()) };
        }
    }
}

impl<T, A: Release> Deref for Box<T, A> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.get()
    }
}

impl<T, A: Release> DerefMut for Box<T, A> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.get_mut()
    }
}

// SAFETY: Moving the box moves its allocator handle and unique value owner together; Release's
// contract preserves the domain for live blocks, and T can be transferred between threads.
unsafe impl<T: Send, A: Release + Send> Send for Box<T, A> {}

// SAFETY: Shared access only exposes `&T`, while allocator access is shared and synchronized
// according to A's Sync implementation.
unsafe impl<T: Sync, A: Release + Sync> Sync for Box<T, A> {}
