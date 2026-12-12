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

#[cfg(feature = "hash")]
use ax::hash::{HashMap, HashSet};
#[cfg(feature = "hash")]
use core::hash::BuildHasher;
#[cfg(feature = "hash")]
use kernel::{TryExtend, TryReserve};

#[cfg(feature = "hash-tpht")]
use ax::hash::ChainedMap;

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

#[cfg(feature = "hash")]
pub fn hash_contract<'a, A: Release, S: BuildHasher + Clone>(
    builder: S,
    source: A,
    target: &'a dyn Release,
) -> Result<HashSet<u32, &'a dyn Release, S>, ReserveError> {
    let mut map = HashMap::<u32, u32, _, _>::with_hasher_in(builder.clone(), source);
    TryReserve::try_reserve(&mut map, 3)?;
    TryExtend::try_extend(&mut map, &mut [(1, 1), (2, 3)].into_iter()).map_err(|e| e.error())?;
    let _copy = rebind(&map, target)?;
    let mut set = HashSet::<u32, _, _>::with_hasher_in(builder, target);
    set.try_insert(2).map_err(|e| e.error())?;
    duplicate(&set)
}

#[cfg(feature = "hash-tpht")]
pub fn hash_chain<A: Release, S: BuildHasher>(builder: S, alloc: A) -> Result<(), ReserveError> {
    let mut map = ChainedMap::<u64, u64, _, _>::with_hasher_in(builder, alloc);
    map.try_insert(4, 5).map_err(|e| e.error())?;
    let _removed = map.remove(&4);
    Ok(())
}
