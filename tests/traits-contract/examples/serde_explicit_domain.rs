//! Compile-fail independently for each type: Deserialize is not an allocator source.
use kernel::Release;
use serde::Deserialize;
use std::hash::{BuildHasherDefault, DefaultHasher};
fn read<'de, T: Deserialize<'de>>() {}
fn rejected<'de, A: Release + Default + 'de>() {
    #[cfg(feature = "bitvec")]
    read::<'de, ax::bitvec::BitVec<A>>();
    #[cfg(feature = "thinvec")]
    read::<'de, ax::thinvec::ThinVec<u8, A>>();
    #[cfg(feature = "box")]
    read::<'de, ax::boxed::Box<u8, A>>();
    #[cfg(feature = "cow")]
    read::<'de, ax::cow::Cow<'de, str, A>>();
    #[cfg(feature = "rc")]
    read::<'de, ax::rc::Rc<u8, A>>();
    #[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
    read::<'de, ax::arc::Arc<u8, A>>();
    #[cfg(feature = "rangemap")]
    read::<'de, ax::rangemap::RangeMap<u8, bool, A>>();
    #[cfg(feature = "rangemap")]
    read::<'de, ax::rangemap::RangeSet<u8, A>>();
    #[cfg(feature = "indexmap")]
    read::<'de, ax::indexmap::IndexMap<u8, bool, A, BuildHasherDefault<DefaultHasher>>>();
    #[cfg(feature = "indexmap")]
    read::<'de, ax::indexmap::IndexSet<u8, A, BuildHasherDefault<DefaultHasher>>>();
    #[cfg(feature = "slotmap")]
    read::<'de, ax::slotmap::SlotMap<u8, A>>();
    #[cfg(feature = "indextree")]
    read::<'de, ax::indextree::Forest<u8, A>>();
    #[cfg(feature = "graph")]
    read::<'de, ax::graph::DiGraph<u8, u8, A, A>>();
}
fn main() {}
