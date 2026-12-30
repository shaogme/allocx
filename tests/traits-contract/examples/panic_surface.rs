// No implementation and no constructors are supplied by this consumer.
// It asserts that every marked method exists *only* on the selected leaf's panic API.
#![allow(dead_code)]

struct Token;

#[cfg(feature = "vec")]
fn vec<A: kernel::Release>() {
    let _ = <ax::vec::Vec<u32, A>>::with_capacity_in;
    let _ = <ax::vec::Vec<u32, A>>::reserve;
    let _ = <ax::vec::Vec<u32, A>>::extend_from_slice;
    let _ = <ax::vec::Vec<u32, A>>::shrink_exact;
    let _ = <ax::vec::Vec<u32, A>>::shrink_request;
}

#[cfg(feature = "string")]
fn string<A: kernel::Release>() {
    let _ = <ax::string::String<A>>::with_capacity_in;
    let _ = <ax::string::String<A>>::from_str_in;
    let _ = <ax::string::String<A>>::reserve;
    let _ = <ax::string::String<A>>::push;
    let _ = <ax::string::String<A>>::push_str;
    let _ = <ax::string::String<A>>::insert_str;
}

#[cfg(feature = "deque")]
fn deque<A: kernel::Release>() {
    let _ = <ax::deque::VecDeque<u32, A>>::with_capacity_in;
    let _ = <ax::deque::VecDeque<u32, A>>::reserve;
    let _ = <ax::deque::VecDeque<u32, A>>::insert;
    let _ = <ax::deque::LinkedList<u32, A>>::push_front;
    let _ = <ax::deque::LinkedList<u32, A>>::push_back;
    let _ = <ax::deque::CursorMut<'_, u32, A>>::insert;
}

#[cfg(feature = "binary-heap")]
fn binary_heap<A: kernel::Release>() {
    let _ = <ax::binary_heap::BinaryHeap<u32, A>>::with_capacity_in;
    let _ = <ax::binary_heap::BinaryHeap<u32, A>>::reserve;
}

#[cfg(feature = "box")]
fn boxed<A: kernel::Release>() {
    let _ = <ax::boxed::Box<Token, A>>::new_in;
}

#[cfg(feature = "rc")]
fn rc<A: kernel::Release>() {
    let _ = <ax::rc::Rc<Token, A>>::new_in;
}

#[cfg(feature = "arc")]
fn arc<A: kernel::Release>() {
    let _ = <ax::arc::Arc<Token, A>>::new_in;
}

#[cfg(feature = "cow")]
fn cow<A: kernel::Release>() {
    let _ = <ax::cow::Cow<'_, str, A>>::to_mut;
}

#[cfg(feature = "btree")]
fn btree<A: kernel::Release>() {
    let _ = <ax::btree::BTreeMap<u32, Token, A>>::insert;
    let _ = <ax::btree::BTreeMap<u32, Token, A>>::entry;
    let _ = <ax::btree::BTreeMap<u32, Token, A>>::range::<u32, core::ops::Range<u32>>;
    let _ = <ax::btree::BTreeMap<u32, Token, A>>::range_mut::<u32, core::ops::Range<u32>>;
    let _ = <ax::btree::BTreeSet<u32, A>>::insert;
    let _ = <ax::btree::BTreeSet<u32, A>>::range::<u32, core::ops::Range<u32>>;
}

#[cfg(feature = "hash")]
fn hash<A: kernel::Release, S: core::hash::BuildHasher>() {
    let _ = <ax::hash::HashMap<u32, Token, A, S>>::with_capacity_and_hasher_in;
    let _ = <ax::hash::HashMap<u32, Token, A, S>>::reserve;
    let _ = <ax::hash::HashMap<u32, Token, A, S>>::shrink_to_fit;
    let _ = <ax::hash::HashMap<u32, Token, A, S>>::entry;
    let _ = <ax::hash::HashSet<u32, A, S>>::with_capacity_and_hasher_in;
    let _ = <ax::hash::HashSet<u32, A, S>>::reserve;
    let _ = <ax::hash::HashSet<u32, A, S>>::shrink_to_fit;
    let _ = <ax::hash::VacantEntry<'_, u32, Token, A, S>>::insert;
}

#[cfg(feature = "indexmap")]
fn indexmap<A: kernel::Release, S: core::hash::BuildHasher>() {
    let _ = <ax::indexmap::IndexMap<u32, Token, A, S>>::with_capacity_and_hasher_in;
    let _ = <ax::indexmap::IndexMap<u32, Token, A, S>>::reserve;
    let _ = <ax::indexmap::IndexSet<u32, A, S>>::with_capacity_and_hasher_in;
    let _ = <ax::indexmap::IndexSet<u32, A, S>>::reserve;
}

#[cfg(feature = "thinvec")]
fn thinvec<A: kernel::Release>() {
    let _ = <ax::thinvec::ThinVec<Token, A>>::with_capacity_in;
    let _ = <ax::thinvec::ThinVec<Token, A>>::reserve;
    let _ = <ax::thinvec::ThinVec<Token, A>>::push;
}

#[cfg(feature = "bitvec")]
fn bitvec<A: kernel::Release>() {
    let _ = <ax::bitvec::BitVec<A>>::with_capacity_bits_in;
    let _ = <ax::bitvec::BitVec<A>>::reserve_bits;
    let _ = <ax::bitvec::BitVec<A>>::push;
    let _ = <ax::bitvec::BitVec<A>>::resize_bits;
    let _ = <ax::bitvec::BitVec<A>>::from_elem_in;
    let _ = <ax::bitvec::BitVec<A>>::extend_bits_from::<A>;
    let _ = <ax::bitvec::BitVec<A>>::from_lsb0_bytes_in;
}

#[cfg(feature = "slotmap")]
fn slotmap<A: kernel::Release>() {
    let _ = <ax::slotmap::SlotMap<Token, A>>::with_capacity_in;
    let _ = <ax::slotmap::SlotMap<Token, A>>::with_capacity_and_key_in;
    let _ = <ax::slotmap::SlotMap<Token, A>>::insert;
    let _ = <ax::slotmap::SlotMap<Token, A>>::reserve;
}

#[cfg(feature = "indextree")]
fn indextree<A: kernel::Release>() {
    let _ = <ax::indextree::Forest<Token, A>>::insert_at_or_panic;
    let _ = <ax::indextree::Forest<Token, A>>::reserve_nodes;
}

#[cfg(feature = "graph")]
fn graph<A: kernel::Release>() {
    let _ = <ax::graph::Graph<Token, Token, A, A>>::add_node_or_panic;
    let _ = <ax::graph::Graph<Token, Token, A, A>>::link_or_panic;
}

#[cfg(feature = "rangemap")]
fn rangemap<A: kernel::Release>() {
    let _ = <ax::rangemap::RangeMap<u32, u32, A>>::assign_or_panic;
    let _ = <ax::rangemap::RangeMap<u32, u32, A>>::erase_or_panic;
    let _ = <ax::rangemap::RangeSet<u32, A>>::cover_or_panic;
    let _ = <ax::rangemap::RangeSet<u32, A>>::uncover_or_panic;
}

#[cfg(feature = "scratch")]
fn scratch<S: ax::source::ExtentSource>() {
    let _ = <ax::ScratchVec<'_, '_, Token, S, ax::arena::Bump, 2>>::reserve;
    let _ = <ax::ScratchVec<'_, '_, Token, S, ax::arena::Bump, 2>>::push;
}

fn main() {}
