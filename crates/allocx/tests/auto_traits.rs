#[cfg(any(
    feature = "vec",
    feature = "string",
    feature = "deque",
    feature = "binary-heap",
    feature = "box",
    feature = "btree",
    feature = "cow",
    all(feature = "arc", target_has_atomic = "ptr")
))]
use allocx::core::Release;

#[cfg(feature = "vec")]
use allocx::vec::Vec;

#[cfg(feature = "string")]
use allocx::string::String;

#[cfg(feature = "deque")]
use allocx::deque::{LinkedList, VecDeque};

#[cfg(feature = "binary-heap")]
use allocx::binary_heap::BinaryHeap;

#[cfg(feature = "box")]
use allocx::boxed::Box;

#[cfg(feature = "btree")]
use allocx::btree::{BTreeMap, BTreeSet};

#[cfg(feature = "cow")]
use allocx::cow::Cow;

#[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
use allocx::arc::{Arc, Weak};

#[cfg(any(
    feature = "vec",
    feature = "string",
    feature = "deque",
    feature = "binary-heap",
    feature = "box",
    feature = "btree",
    feature = "cow",
    all(feature = "arc", target_has_atomic = "ptr")
))]
type SharedAllocator = &'static (dyn Release + Send + Sync);

#[cfg(any(
    feature = "vec",
    feature = "string",
    feature = "deque",
    feature = "binary-heap",
    feature = "box",
    feature = "btree",
    feature = "cow",
    all(feature = "arc", target_has_atomic = "ptr")
))]
fn assert_send_sync<T: Send + Sync>() {}

#[cfg(feature = "vec")]
#[test]
fn vec_traits_follow_element_and_allocator_bounds() {
    assert_send_sync::<Vec<u32, SharedAllocator>>();
}

#[cfg(feature = "string")]
#[test]
fn string_traits_follow_allocator_bounds() {
    assert_send_sync::<String<SharedAllocator>>();
}

#[cfg(feature = "deque")]
#[test]
fn deque_traits_follow_element_and_allocator_bounds() {
    assert_send_sync::<VecDeque<u32, SharedAllocator>>();
    assert_send_sync::<LinkedList<u32, SharedAllocator>>();
}

#[cfg(feature = "binary-heap")]
#[test]
fn heap_traits_follow_element_and_allocator_bounds() {
    assert_send_sync::<BinaryHeap<u32, SharedAllocator>>();
}

#[cfg(feature = "box")]
#[test]
fn box_traits_follow_element_and_allocator_bounds() {
    assert_send_sync::<Box<u32, SharedAllocator>>();
}

#[cfg(feature = "btree")]
#[test]
fn btree_traits_follow_element_and_allocator_bounds() {
    assert_send_sync::<BTreeMap<u32, u32, SharedAllocator>>();
    assert_send_sync::<BTreeSet<u32, SharedAllocator>>();
}

#[cfg(feature = "cow")]
#[test]
fn cow_traits_follow_borrow_and_allocator_bounds() {
    assert_send_sync::<Cow<'static, str, SharedAllocator>>();
    assert_send_sync::<Cow<'static, [u32], SharedAllocator>>();
}

#[cfg(all(feature = "arc", target_has_atomic = "ptr"))]
#[test]
fn arc_and_weak_require_only_a_send_allocator_handle() {
    fn assert_arc_bounds<T: Send + Sync, A: Release + Send>() {
        assert_send_sync::<Arc<T, A>>();
        assert_send_sync::<Weak<T, A>>();
    }

    assert_arc_bounds::<u32, SharedAllocator>();
}
