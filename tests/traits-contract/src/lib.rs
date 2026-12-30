#![no_std]

use ax::core::{TryClone, TryDefault, TryDefaultIn, TryMapIn};
use kernel::{
    MapBuildError, RecoverBuild, Release, ReserveError, TryCloneIn, TryExtend, TryFromIterIn,
};

#[cfg(feature = "cow")]
use ax::cow::{Cow, ToOwnedIn};
#[cfg(feature = "cow")]
use core::borrow::{Borrow, BorrowMut};
#[cfg(feature = "cow")]
use kernel::{BuildInError, TryFromBorrowedIn};

#[cfg(feature = "vec")]
use ax::vec::Vec;

#[cfg(feature = "thinvec")]
use ax::thinvec::ThinVec;

#[cfg(feature = "box")]
use ax::boxed::Box;

#[cfg(feature = "rc")]
use ax::rc::Rc;

#[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
use ax::arc::Arc;

#[cfg(feature = "slotmap")]
use ax::slotmap::{MapKey, SlotMap};

#[cfg(feature = "indextree")]
use ax::indextree::Forest;

#[cfg(all(feature = "string", feature = "panic-api"))]
use ax::string::String;

#[cfg(feature = "binary-heap")]
use ax::binary_heap::BinaryHeap;

#[cfg(all(feature = "btree", feature = "panic-api"))]
use ax::btree::{BTreeMap, BTreeSet, Classic};

#[cfg(feature = "deque")]
use ax::deque::{IntoIter, LinkedList, LinkedListIntoIter, VecDeque};

#[cfg(feature = "panic-api")]
use ax::{
    PanicClone,
    core::panic_report::{DescribePanic, PanicCause},
};

#[cfg(feature = "hash")]
use ax::hash::{HashMap, HashSet};
#[cfg(feature = "hash")]
use core::hash::BuildHasher;
#[cfg(feature = "hash")]
use kernel::TryReserve;

#[cfg(feature = "hash-tpht")]
use ax::hash::ChainedMap;

pub struct Local(u8);

pub struct Failure;

#[cfg(feature = "panic-api")]
impl DescribePanic for Failure {
    fn panic_cause(&self) -> PanicCause {
        PanicCause::external(12, 34)
    }
}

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

pub fn mapped<'a, C, U, E, F>(
    source: &C,
    target: &'a mut dyn Release,
    transform: F,
) -> Result<C::Mapped<U, &'a mut dyn Release>, MapBuildError<E>>
where
    C: TryMapIn,
    F: FnMut(&C::Item) -> Result<U, E>,
{
    <C as TryMapIn>::try_map_in(source, target, transform)
}

pub fn explicit_default<C: TryDefaultIn>(allocator: C::DefaultAllocator) -> Result<C, C::Error> {
    C::try_default_in(allocator)
}

pub fn selected_default<C: TryDefault>() -> Result<C, C::Error> {
    C::try_default()
}

#[cfg(feature = "vec")]
pub fn vec_map<'a, A: Release>(
    source: &Vec<Local, A>,
    target: &'a mut dyn Release,
) -> Result<Vec<u64, &'a mut dyn Release>, MapBuildError<Failure>> {
    mapped(source, target, |value| Ok(u64::from(value.0)))
}

#[cfg(feature = "thinvec")]
pub fn thin_map<'a, A: Release>(
    source: &ThinVec<Local, A>,
    target: &'a mut dyn Release,
) -> Result<ThinVec<u64, &'a mut dyn Release>, MapBuildError<Failure>> {
    mapped(source, target, |value| Ok(u64::from(value.0)))
}

#[cfg(feature = "deque")]
pub fn deque_map<'a, A: Release>(
    source: &VecDeque<Local, A>,
    target: &'a mut dyn Release,
) -> Result<VecDeque<u64, &'a mut dyn Release>, MapBuildError<Failure>> {
    mapped(source, target, |value| Ok(u64::from(value.0)))
}

#[cfg(feature = "box")]
pub fn box_default<A: Release>(a: A) -> Result<Box<u32, A>, kernel::BuildError<u32, A>> {
    explicit_default(a)
}

#[cfg(feature = "rc")]
pub fn rc_default<A: Release>(a: A) -> Result<Rc<u32, A>, kernel::BuildError<u32, A>> {
    explicit_default(a)
}

#[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
pub fn arc_default<A: Release>(a: A) -> Result<Arc<u32, A>, kernel::BuildError<u32, A>> {
    explicit_default(a)
}

#[cfg(feature = "indextree")]
pub fn forest_default<A: Release>(a: A) -> Result<Forest<Local, A>, core::convert::Infallible> {
    explicit_default(a)
}

#[cfg(feature = "hash")]
pub fn hash_default<A: Release, S: BuildHasher + Default>(
    a: A,
) -> Result<HashMap<Local, Local, A, S>, core::convert::Infallible> {
    explicit_default(a)
}

#[cfg(feature = "slotmap")]
pub fn slotmap_collect<A: Release, K: MapKey>(
    a: A,
    value: Local,
) -> Result<SlotMap<Local, A, K>, ReserveError> {
    <SlotMap<Local, A, K> as TryFromIterIn>::try_from_iter_in([value], a)
        .map_err(|e| e.into_parts().error)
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

pub fn streaming<C, T>(allocator: C::Allocator, first: T, second: T) -> Result<C, ReserveError>
where
    C: TryFromIterIn<Item = T> + TryExtend<T>,
{
    let mut out = <C as TryFromIterIn>::try_from_iter_in([first], allocator)
        .map_err(|error| error.into_parts().error)?;
    TryExtend::try_extend(&mut out, &mut [second].into_iter()).map_err(|error| error.error())?;
    Ok(out)
}

#[cfg(feature = "deque")]
pub fn walk<A: Release>(alloc: &A) -> Result<u32, ReserveError> {
    let mut ring = streaming::<VecDeque<u32, _>, _>(alloc, 1, 2)?;
    let mut list = LinkedList::try_from_iter_in([1, 2], alloc).map_err(|e| e.error())?;
    list.try_extend(&mut [3].into_iter())
        .map_err(|e| e.error())?;
    for i in &mut list {
        *i += 1;
    }
    for i in &mut ring {
        *i += 1;
    }
    for &i in &ring {
        list.try_push_back(i).map_err(|e| e.error())?;
    }
    for &i in &list {
        ring.try_push_back(i).map_err(|e| e.error())?;
    }
    let left: IntoIter<_, _> = ring.into_iter();
    let right: LinkedListIntoIter<_, _> = list.into_iter();
    Ok(left.rev().chain(right).sum())
}

#[cfg(feature = "hash")]
pub fn supplied_hash<A: Release, S: BuildHasher>(
    a: A,
    s: S,
) -> Result<HashMap<u32, u32, A, S>, ReserveError> {
    let mut out = HashMap::<_, _, _, _>::with_hasher_in(s, a);
    out.try_extend(&mut [(1, 2)].into_iter())
        .map_err(|e| e.error())?;
    out.try_extend(&mut [(2, 3)].into_iter())
        .map_err(|e| e.error())?;
    #[cfg(feature = "panic-api")]
    out.extend([(3, 4)]);
    Ok(out)
}

#[cfg(all(
    feature = "panic-api",
    any(
        feature = "vec",
        feature = "string",
        feature = "deque",
        feature = "binary-heap",
        feature = "btree",
    )
))]
pub fn append_in<A: Release>(a: &A) {
    #[cfg(feature = "vec")]
    Vec::new_in(a).extend([1]);
    #[cfg(feature = "string")]
    String::new_in(a).extend(['a']);
    #[cfg(feature = "deque")]
    {
        VecDeque::new_in(a).extend([1]);
        LinkedList::new_in(a).extend([1]);
    }
    #[cfg(feature = "binary-heap")]
    BinaryHeap::new_in(a).extend([1]);
    #[cfg(feature = "btree")]
    {
        BTreeMap::new_in(a).extend([(1, 1)]);
        BTreeSet::new_in(a).extend([1]);
        BTreeMap::<_, _, _, Classic>::with_backend_in(a).extend([(1, 1)]);
        BTreeSet::<_, _, Classic>::with_backend_in(a).extend([1]);
    }
}

#[cfg(feature = "binary-heap")]
pub fn reserve_unordered<T>(heap: &mut BinaryHeap<T, &dyn Release>) -> Result<(), ReserveError> {
    heap.try_reserve_with(1, kernel::typed::ReservePolicy::grow())?;
    kernel::TryReserve::try_reserve(heap, 1)
}

#[cfg(feature = "deque")]
pub fn push_without_clone<T>(
    ring: &mut VecDeque<T, &dyn Release>,
    v: T,
) -> Result<(), kernel::PushError<T>> {
    ring.try_push_front_with(v, kernel::typed::ReservePolicy::known())
}
