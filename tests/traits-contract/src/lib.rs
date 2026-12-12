#![no_std]

use ax::core::TryClone;
use kernel::{Release, ReserveError, TryCloneIn};

#[cfg(feature = "cow")]
use ax::cow::{Cow, ToOwnedIn};
#[cfg(feature = "cow")]
use core::borrow::{Borrow, BorrowMut};
#[cfg(feature = "cow")]
use kernel::{BuildInError, TryFromBorrowedIn};

#[cfg(feature = "vec")]
use ax::vec::Vec;

#[cfg(feature = "panic-api")]
use ax::PanicClone;

pub struct Local(u8);

pub struct Failure;

impl TryClone for Local {
    type Error = Failure;

    fn try_clone(&self) -> Result<Self, Failure> {
        Ok(Self(self.0))
    }
}

pub fn duplicate<T: kernel::TryClone>(item: &T) -> Result<T, T::Error> {
    <T as TryClone>::try_clone(item)
}

pub fn rebind<'a, C: TryCloneIn>(
    source: &C,
    handle: &'a dyn Release,
) -> Result<C::Cloned<&'a dyn Release>, ReserveError> {
    <C as TryCloneIn>::try_clone_in(source, handle)
}

#[cfg(feature = "panic-api")]
pub fn adapt(item: Local) -> Local {
    PanicClone::new(item).clone().into_inner()
}

#[cfg(feature = "vec")]
pub fn non_clone_source<'a, A: Release>(
    source: &Vec<u8, A>,
    target: &'a dyn Release,
) -> Result<Vec<u8, &'a dyn Release>, ReserveError> {
    rebind(source, target)
}

#[cfg(feature = "cow")]
pub struct View(u8);

#[cfg(feature = "cow")]
pub struct Owner<'a, A: Release> {
    view: View,
    handle: &'a A,
}

#[cfg(feature = "cow")]
impl<A: Release> Borrow<View> for Owner<'_, A> {
    fn borrow(&self) -> &View {
        &self.view
    }
}

#[cfg(feature = "cow")]
impl<A: Release> BorrowMut<View> for Owner<'_, A> {
    fn borrow_mut(&mut self) -> &mut View {
        &mut self.view
    }
}

#[cfg(feature = "cow")]
impl<'a, A: Release> TryFromBorrowedIn<View, &'a A> for Owner<'a, A> {
    fn try_from_borrowed_in(value: &View, handle: &'a A) -> Result<Self, BuildInError<&'a A>> {
        Ok(Self {
            view: View(value.0),
            handle,
        })
    }
}

#[cfg(feature = "cow")]
impl<'a, A: Release> ToOwnedIn<&'a A> for View {
    type Owned = Owner<'a, A>;
}

#[cfg(feature = "cow")]
pub fn own<'a, A: Release>(view: &'a View, handle: &'a A) -> Result<&'a A, BuildInError<&'a A>> {
    let mut value = Cow::borrowed(view, handle);
    Ok(value.try_to_mut()?.handle)
}
