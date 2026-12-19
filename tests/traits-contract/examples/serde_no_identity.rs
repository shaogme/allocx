//! Compile-fail: an instance-local opaque key, shared reference and weak handle have no implicit codec.
use kernel::Release;
use serde::{Deserialize, Serialize};
fn read<'de, T: Deserialize<'de>>() {}
fn write<T: Serialize>() {}
fn rejected<'de, A: Release>() {
    #[cfg(feature = "slotmap")]
    {
        read::<'de, ax::slotmap::SlotKey>();
        write::<ax::slotmap::SlotKey>();
        write::<ax::slotmap::SlotMap<u8, A>>();
    }
    #[cfg(feature = "graph")]
    {
        read::<'de, ax::graph::NodeId>();
        read::<'de, ax::graph::EdgeId>();
        write::<ax::graph::NodeId>();
        write::<ax::graph::EdgeId>();
        write::<ax::graph::DiGraph<u8, u8, A, A>>();
    }
    #[cfg(feature = "indextree")]
    {
        read::<'de, ax::indextree::NodeId>();
        write::<ax::indextree::NodeId>();
        write::<ax::indextree::Forest<u8, A>>();
    }
    #[cfg(feature = "rc")]
    {
        write::<ax::rc::Rc<u8, A>>();
        write::<ax::rc::Weak<u8, A>>();
        read::<'de, ax::rc::Weak<u8, A>>();
    }
    #[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
    {
        write::<ax::arc::Arc<u8, A>>();
        write::<ax::arc::Weak<u8, A>>();
        read::<'de, ax::arc::Weak<u8, A>>();
    }
}
fn main() {}
