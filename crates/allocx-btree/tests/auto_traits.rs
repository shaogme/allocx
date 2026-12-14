use core::cell::Cell;

use allocx_btree::{
    BTreeMap, BTreeSet, IntoIter, Iter, IterMut, Keys, Range, RangeMut, SetIntoIter, SetIter,
    SetRange, Values, ValuesMut,
};
use allocx_core::Release;

type SharedAllocator = &'static (dyn Release + Send + Sync);

fn assert_send_sync<T: Send + Sync>() {}

fn assert_send<T: Send>() {}

fn assert_clone<T: Clone>() {}

#[test]
fn map_and_set_follow_payload_and_allocator_bounds() {
    assert_send_sync::<BTreeMap<u32, u64, SharedAllocator>>();
    assert_send_sync::<BTreeSet<u32, SharedAllocator>>();
}

#[test]
fn iterators_follow_their_borrow_and_payload_bounds() {
    struct NonClone;
    assert_clone::<Range<'static, NonClone, NonClone>>();
    assert_clone::<SetRange<'static, NonClone>>();
    assert_send_sync::<Iter<'static, u32, u64>>();
    assert_send_sync::<IterMut<'static, u32, u64>>();
    assert_send_sync::<Range<'static, u32, u64>>();
    assert_send_sync::<RangeMut<'static, u32, u64>>();
    assert_send_sync::<Keys<'static, u32, u64>>();
    assert_send_sync::<Values<'static, u32, u64>>();
    assert_send_sync::<ValuesMut<'static, u32, u64>>();
    assert_send_sync::<SetIter<'static, u32>>();
    assert_send_sync::<SetRange<'static, u32>>();
    assert_send_sync::<IntoIter<u32, u64, SharedAllocator>>();
    assert_send_sync::<SetIntoIter<u32, SharedAllocator>>();
    assert_send::<IterMut<'static, Cell<()>, Cell<()>>>();
    assert_send::<RangeMut<'static, Cell<()>, Cell<()>>>();
}
