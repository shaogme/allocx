//! Copy-on-write views for `str` and slices with fallible, allocator-aware ownership.
//! A borrowed value becomes owned only when mutable access is requested.
#![no_std]

#[cfg(feature = "serde")]
mod serde_impl;
#[cfg(feature = "serde")]
pub use serde_impl::{CowSliceOwnedSeed, CowStrOwnedSeed};

pub use allocx_core::BuildInError as CowBuildError;

use core::{borrow::Borrow, convert::AsRef, ops::Deref};

use allocx_core::{Release, TryFromBorrowedIn};
use allocx_string::String;
use allocx_vec::Vec;

#[cfg(feature = "serde")]
use serde::{Serialize, Serializer};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{PanicReport, Site};

/// Selects the owned representation of a borrowed view for an allocator handle.
pub trait ToOwnedIn<A: Release> {
    /// The owner supplies the construction algorithm and both borrowed views.
    type Owned: TryFromBorrowedIn<Self, A>;

    /// Creates an owned copy, preserving the allocator handle if allocation fails.
    fn try_to_owned_in(&self, allocator: A) -> Result<Self::Owned, CowBuildError<A>> {
        <Self::Owned as TryFromBorrowedIn<Self, A>>::try_from_borrowed_in(self, allocator)
    }
}

impl<'a, A: Release + ?Sized> ToOwnedIn<&'a A> for str {
    type Owned = String<&'a A>;
}

impl<'a, T: Clone, A: Release + ?Sized> ToOwnedIn<&'a A> for [T] {
    type Owned = Vec<T, &'a A>;
}

/// A borrowed value that is copied into the selected allocator on its first mutable access.
pub enum Cow<'a, B: ?Sized, A: Release + ?Sized>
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

impl<'a, B: ?Sized, A: Release + ?Sized> Cow<'a, B, A>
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

    /// Like [`Self::try_to_mut`], but panics if forming the owned representation fails.
    /// An already owned value is returned without copying it.
    #[cfg(feature = "panic-api")]
    #[track_caller]
    pub fn to_mut(&mut self) -> &mut <B as ToOwnedIn<&'a A>>::Owned {
        PanicReport::or_raise(self.try_to_mut(), const { Site::new("Cow::to_mut") })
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

impl<'a, B: ?Sized, A: Release + ?Sized> Deref for Cow<'a, B, A>
where
    B: ToOwnedIn<&'a A>,
{
    type Target = B;

    fn deref(&self) -> &Self::Target {
        <Self as AsRef<B>>::as_ref(self)
    }
}

impl<'a, B: ?Sized, A: Release + ?Sized> AsRef<B> for Cow<'a, B, A>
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

#[cfg(feature = "serde")]
impl<'a, B, A> Serialize for Cow<'a, B, A>
where
    B: Serialize + ToOwnedIn<&'a A> + ?Sized,
    A: Release + ?Sized,
{
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.as_ref().serialize(s)
    }
}
