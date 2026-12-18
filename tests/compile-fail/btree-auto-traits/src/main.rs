use std::{cell::Cell, rc::Rc};

use allocx_btree::{Classic, BTreeMap as OrderedBTreeMap, BTreeSet as OrderedBTreeSet, Iter as OrderedIter, RangeMut as OrderedRangeMut};

type BTreeMap<K, V, A> = OrderedBTreeMap<K, V, A, Classic>;
type BTreeSet<K, A> = OrderedBTreeSet<K, A, Classic>;
type Iter<'a, K, V> = OrderedIter<'a, K, V, Classic>;
type RangeMut<'a, K, V> = OrderedRangeMut<'a, K, V, Classic>;
use allocx_core::Release;

type SharedAllocator = &'static (dyn Release + Send + Sync);

fn assert_send<T: Send>() {}
fn assert_sync<T: Sync>() {}

fn main() {
    assert_send::<BTreeMap<(), (), &'static dyn Release>>();
    assert_sync::<BTreeSet<(), &'static dyn Release>>();
    assert_send::<BTreeMap<Rc<()>, (), SharedAllocator>>();
    assert_sync::<BTreeMap<Cell<()>, (), SharedAllocator>>();
    assert_send::<BTreeSet<Rc<()>, SharedAllocator>>();
    assert_sync::<BTreeSet<Cell<()>, SharedAllocator>>();
    assert_send::<Iter<'static, Cell<()>, ()>>();
    assert_send::<RangeMut<'static, (), Rc<()>>>();
    assert_sync::<RangeMut<'static, Cell<()>, ()>>();
}
