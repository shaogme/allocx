//! An allocator-aware, exclusively owned pointer for sized values.
//! Construction requires an explicit allocator handle and reports allocation failure fallibly.
#![no_std]
#![forbid(unsafe_code)]

pub use allocx_core::{BuildError as BoxAllocError, BuildParts as BoxAllocParts};

use core::ops::{Deref, DerefMut};

use allocx_core::{
    AllocatorAware, Release, ReserveError, TryClone, TryCloneIn, TryNewIn, typed::OwnedValue,
};

/// An exclusively owned value allocated in an explicit allocator domain.
pub struct Box<T, A: Release> {
    owner: OwnedValue<T, A>,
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
    #[inline(always)]
    fn try_new_in(value: T, allocator: A) -> Result<Self, BoxAllocError<T, A>> {
        Self::try_new_in(value, allocator)
    }
}

impl<T, A: Release> Box<T, A> {
    #[cfg(feature = "panic-api")]
    /// Like [`Self::try_new_in`], but panics if storage cannot be acquired.
    /// To recover the value and allocator on refusal, use the fallible constructor.
    #[track_caller]
    pub fn new_in(value: T, allocator: A) -> Self {
        match Self::try_new_in(value, allocator).map_err(drop) {
            Ok(value) => value,
            Err(()) => panic!("allocx: new_in failed"),
        }
    }

    /// Allocates one slot and moves `value` into it, preserving both inputs on failure.
    #[inline(always)]
    pub fn try_new_in(value: T, allocator: A) -> Result<Self, BoxAllocError<T, A>> {
        OwnedValue::try_new_in(value, allocator).map(|owner| Self { owner })
    }

    /// Returns the allocator handle for this box's allocation domain.
    pub const fn allocator(&self) -> &A {
        self.owner.allocator()
    }

    /// Returns a shared reference to the owned value.
    pub fn get(&self) -> &T {
        self.owner.get()
    }

    /// Returns an exclusive reference to the owned value.
    pub fn get_mut(&mut self) -> &mut T {
        self.owner.get_mut()
    }

    /// Moves the value out and releases its storage without running the value's destructor.
    pub fn into_inner(self) -> T {
        self.owner.into_inner()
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
        self.owner
            .try_clone_in(allocator)
            .map(|owner| Box { owner })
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
