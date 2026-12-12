use std::{cell::Cell, rc::Rc};

use allocx_btree::{BTreeMap, BTreeSet, Iter, RangeMut};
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
