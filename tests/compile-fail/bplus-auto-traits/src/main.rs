use std::{cell::Cell, rc::Rc};

use allocx_bplus::{BPlusTreeMap, BPlusTreeSet, Iter, RangeMut};
use allocx_core::Release;

type SharedAllocator = &'static (dyn Release + Send + Sync);

fn assert_send<T: Send>() {}
fn assert_sync<T: Sync>() {}

fn main() {
    assert_send::<BPlusTreeMap<Rc<()>, (), SharedAllocator>>();
    assert_sync::<BPlusTreeMap<Cell<()>, (), SharedAllocator>>();
    assert_send::<BPlusTreeSet<Rc<()>, SharedAllocator>>();
    assert_sync::<BPlusTreeSet<Cell<()>, SharedAllocator>>();
    assert_send::<Iter<'static, Cell<()>, ()>>();
    assert_sync::<RangeMut<'static, Cell<()>, ()>>();
}
