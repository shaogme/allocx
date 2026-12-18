use core::{alloc::Layout, mem::MaybeUninit};

use allocx::{
    arena::{Arena, Bump},
    buffer::BufferSource,
    core::AllocRequest,
    indextree::{
        Forest,
        Position::{LastChild, LastRoot},
    },
};

#[repr(align(16))]
struct Backing([MaybeUninit<u8>; 2048]);

#[inline(never)]
pub(super) fn exercise() -> bool {
    let mut bytes = Backing([MaybeUninit::uninit(); 2048]);
    let Ok(request) = AllocRequest::try_new(Layout::new::<Backing>()) else {
        return false;
    };
    let Ok(arena) = Arena::try_new_in(BufferSource::new(&mut bytes.0), request, Bump) else {
        return false;
    };
    let Ok(mut forest) = Forest::try_with_capacity_in(3, &arena) else {
        return false;
    };
    let Ok(root) = forest.try_insert_at(LastRoot, 1u64) else {
        return false;
    };
    let Ok(child) = forest.try_insert_at(LastChild(root), 2) else {
        return false;
    };
    let Ok(leaf) = forest.try_insert_at(LastChild(child), 3) else {
        return false;
    };
    if forest.node(root).map(|node| node.events().count()) != Some(6)
        || forest.remove_promote_children(child) != Ok(2)
        || forest.make_root_last(leaf).is_err()
        || forest.roots().ne([root, leaf])
        || forest.get(child).is_some()
    {
        return false;
    }
    forest.clear();
    forest.is_empty() && forest.get(leaf).is_none()
}
