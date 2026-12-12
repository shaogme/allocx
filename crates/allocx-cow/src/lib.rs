//! Copy-on-write views for `str` and slices with fallible, allocator-aware ownership.
//! A borrowed value becomes owned only when mutable access is requested.
#![no_std]

use core::{
    borrow::{Borrow, BorrowMut},
    convert::AsRef,
    ops::Deref,
};

use allocx_core::{Release, ReserveError};
use allocx_string::String;
use allocx_vec::Vec;

/// A failed copy-on-write conversion and the allocator handle passed to it.
#[derive(Debug)]
pub struct CowBuildError<A> {
    error: ReserveError,
    allocator: A,
}

impl<A> CowBuildError<A> {
    fn new(error: ReserveError, allocator: A) -> Self {
        Self { error, allocator }
    }

    /// Returns the fixed capacity or allocation failure.
    pub const fn error(&self) -> ReserveError {
        self.error
    }

    /// Returns the allocator handle that could not complete the conversion.
    pub fn allocator(&self) -> &A {
        &self.allocator
    }

    /// Recovers the failure and allocator handle.
    pub fn into_parts(self) -> (ReserveError, A) {
        (self.error, self.allocator)
    }
}

/// Fallibly creates an owned representation using an explicit allocator handle.
pub trait ToOwnedIn<A: Release> {
    /// The owned representation exposed through shared and exclusive views of the source type.
    type Owned: Borrow<Self> + BorrowMut<Self>;

    /// Creates an owned copy, preserving the allocator handle if allocation fails.
    fn try_to_owned_in(&self, allocator: A) -> Result<Self::Owned, CowBuildError<A>>;
}

impl<'a, A: Release> ToOwnedIn<&'a A> for str {
    type Owned = String<&'a A>;

    fn try_to_owned_in(&self, allocator: &'a A) -> Result<Self::Owned, CowBuildError<&'a A>> {
        let allocator_copy = allocator;
        let mut owned = match String::try_with_capacity_in(self.len(), allocator) {
            Ok(owned) => owned,
            Err(error) => return Err(CowBuildError::new(error, allocator_copy)),
        };
        if let Err(error) = owned.try_push_str(self) {
            return Err(CowBuildError::new(error, allocator_copy));
        }
        Ok(owned)
    }
}

impl<'a, T: Clone, A: Release> ToOwnedIn<&'a A> for [T] {
    type Owned = Vec<T, &'a A>;

    fn try_to_owned_in(&self, allocator: &'a A) -> Result<Self::Owned, CowBuildError<&'a A>> {
        let allocator_copy = allocator;
        let mut owned = match Vec::try_with_capacity_in(self.len(), allocator) {
            Ok(owned) => owned,
            Err(error) => return Err(CowBuildError::new(error, allocator_copy)),
        };
        for value in self {
            if let Err(error) = owned.try_push(value.clone()) {
                return Err(CowBuildError::new(error.error(), allocator_copy));
            }
        }
        Ok(owned)
    }
}

/// A borrowed value that is copied into the selected allocator on its first mutable access.
pub enum Cow<'a, B: ?Sized, A: Release>
where
    B: ToOwnedIn<&'a A>,
{
    /// A source view and the allocator used if mutable access is requested.
    Borrowed {
        /// The value kept borrowed until mutable access requests ownership.
        value: &'a B,
        /// The allocator used to build the owned representation.
        allocator: &'a A,
    },
    /// An owned value created in the selected allocator.
    Owned(<B as ToOwnedIn<&'a A>>::Owned),
}

impl<'a, B: ?Sized, A: Release> Cow<'a, B, A>
where
    B: ToOwnedIn<&'a A>,
{
    /// Creates a borrowed value without requesting storage.
    pub fn borrowed(value: &'a B, allocator: &'a A) -> Self {
        Self::Borrowed { value, allocator }
    }

    /// Wraps an owned value without copying it.
    pub fn owned(value: <B as ToOwnedIn<&'a A>>::Owned) -> Self {
        Self::Owned(value)
    }

    /// Reports whether the value still refers to its original borrowed source.
    pub const fn is_borrowed(&self) -> bool {
        matches!(self, Self::Borrowed { .. })
    }

    /// Reports whether the value has an owned representation.
    pub const fn is_owned(&self) -> bool {
        matches!(self, Self::Owned(_))
    }

    /// Returns mutable access, owning the value first if it is currently borrowed.
    pub fn try_to_mut(
        &mut self,
    ) -> Result<&mut <B as ToOwnedIn<&'a A>>::Owned, CowBuildError<&'a A>> {
        loop {
            match self {
                Self::Borrowed { value, allocator } => {
                    let owned = value.try_to_owned_in(*allocator)?;
                    *self = Self::Owned(owned);
                }
                Self::Owned(value) => return Ok(value),
            }
        }
    }
}

impl<'a, B: ?Sized, A: Release> Deref for Cow<'a, B, A>
where
    B: ToOwnedIn<&'a A>,
{
    type Target = B;

    fn deref(&self) -> &Self::Target {
        <Self as AsRef<B>>::as_ref(self)
    }
}

impl<'a, B: ?Sized, A: Release> AsRef<B> for Cow<'a, B, A>
where
    B: ToOwnedIn<&'a A>,
{
    fn as_ref(&self) -> &B {
        match self {
            Self::Borrowed { value, .. } => value,
            Self::Owned(value) => Borrow::borrow(value),
        }
    }
}
