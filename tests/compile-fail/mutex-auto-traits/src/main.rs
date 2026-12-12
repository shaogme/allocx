use std::{cell::Cell, rc::Rc};

use allocx_sync::{Mutex, MutexGuard};

fn assert_send<T: Send>() {}
fn assert_send_sync<T: Send + Sync>() {}
fn assert_sync<T: Sync>() {}

fn main() {
    assert_send_sync::<Mutex<Cell<()>>>();
    assert_send_sync::<Mutex<Rc<()>>>();
    assert_sync::<Mutex<Rc<()>>>();
    assert_send::<MutexGuard<'static, Cell<()>>>();
    assert_sync::<MutexGuard<'static, Cell<()>>>();
}
