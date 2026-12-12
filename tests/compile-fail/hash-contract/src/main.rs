use std::{cell::Cell, hash::RandomState, rc::Rc};

use allocx_core::Release;
use allocx_hash::{ChainedSet, HashMap, HashSet};

type Shared = &'static (dyn Release + Send + Sync);

fn assert_send<T: Send>() {}

fn assert_sync<T: Sync>() {}

fn assert_clone<T: Clone>() {}

fn assert_type<T>() {}

fn main() {
    assert_type::<ChainedSet<String, Shared, RandomState>>();
    assert_send::<HashMap<u64, u32, Shared, Rc<()>>>();
    assert_sync::<HashSet<u64, Shared, Cell<()>>>();
    assert_send::<HashSet<u64, &'static dyn Release, RandomState>>();
    assert_sync::<HashMap<u64, u32, &'static dyn Release, RandomState>>();
    assert_send::<HashMap<u64, Rc<()>, Shared, RandomState>>();
    assert_sync::<HashSet<Cell<()>, Shared, RandomState>>();
    assert_clone::<HashMap<u64, u32, Shared, RandomState>>();
}

fn escape(map: &mut HashMap<u64, u32, Shared, RandomState>) -> &'static mut u32 {
    map.get_mut(&1).expect("stored")
}

fn panic_disabled(map: &mut HashMap<u64, u32, Shared, RandomState>) {
    map.insert(1, 2);
}
