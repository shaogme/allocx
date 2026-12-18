use core::cell::Cell;

use allocx_btree::{
    BTreeMap as OrderedBTreeMap, BTreeSet as OrderedBTreeSet, Classic, IntoIter as OrderedIntoIter,
    Iter as OrderedIter, IterMut as OrderedIterMut, Keys as OrderedKeys, Range as OrderedRange,
    RangeMut as OrderedRangeMut, SetIntoIter as OrderedSetIntoIter, SetIter as OrderedSetIter,
    SetRange as OrderedSetRange, Values as OrderedValues, ValuesMut as OrderedValuesMut,
};

use allocx_core::Release;

type BTreeMap<K, V, A> = OrderedBTreeMap<K, V, A, Classic>;
type BTreeSet<K, A> = OrderedBTreeSet<K, A, Classic>;
type IntoIter<K, V, A> = OrderedIntoIter<K, V, A, Classic>;
type Iter<'a, K, V> = OrderedIter<'a, K, V, Classic>;
type IterMut<'a, K, V> = OrderedIterMut<'a, K, V, Classic>;
type Keys<'a, K, V> = OrderedKeys<'a, K, V, Classic>;
type Range<'a, K, V> = OrderedRange<'a, K, V, Classic>;
type RangeMut<'a, K, V> = OrderedRangeMut<'a, K, V, Classic>;
type SetIntoIter<K, A> = OrderedSetIntoIter<K, A, Classic>;
type SetIter<'a, K> = OrderedSetIter<'a, K, Classic>;
type SetRange<'a, K> = OrderedSetRange<'a, K, Classic>;
type Values<'a, K, V> = OrderedValues<'a, K, V, Classic>;
type ValuesMut<'a, K, V> = OrderedValuesMut<'a, K, V, Classic>;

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
