#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_indexmap::IndexSet;
use allocx_testkit::FaultInjectingAllocator;
use core::{
    cell::Cell,
    hash::{BuildHasherDefault, Hash, Hasher},
    num::NonZeroUsize,
    sync::atomic::{AtomicU32, Ordering},
};
use std::{
    hash::DefaultHasher,
    panic::{AssertUnwindSafe, catch_unwind, set_hook, take_hook},
    sync::Arc,
    thread::panicking,
};

type Build = BuildHasherDefault<DefaultHasher>;

struct Key<'a> {
    id: u32,
    clean_drops: &'a Cell<usize>,
}

impl Drop for Key<'_> {
    fn drop(&mut self) {
        if !panicking() {
            self.clean_drops.set(self.clean_drops.get() + 1);
        }
    }
}

impl Hash for Key<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl PartialEq for Key<'_> {
    fn eq(&self, rhs: &Self) -> bool {
        self.id == rhs.id
    }
}

impl Eq for Key<'_> {}

// The test binary deliberately has one test; it can restore its own process-local hook.
#[test]
fn set_panics_preserve_reason_call_site_and_preunwind_ownership() {
    let drops = Cell::new(0);
    let line = Arc::new(AtomicU32::new(0));
    let seen = line.clone();
    let previous = take_hook();
    set_hook(Box::new(move |info| {
        if let Some(location) = info.location()
            && location.file() == file!()
        {
            seen.store(location.line(), Ordering::Relaxed);
        }
    }));
    let expected = Cell::new(0);
    let overflow = catch_unwind(AssertUnwindSafe(|| {
        let mut set = IndexSet::<u32, _, _>::with_hasher_in(Build::default(), HostSystem);
        expected.set(line!() + 1);
        set.reserve(usize::MAX);
    }));
    let observed = line.load(Ordering::Relaxed);
    let key = |id| Key {
        id,
        clean_drops: &drops,
    };
    let mut refused = IndexSet::with_hasher_in(
        Build::default(),
        FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(2)),
    );
    let allocation = catch_unwind(AssertUnwindSafe(|| refused.extend([key(1), key(2)])));
    set_hook(previous);
    let message = overflow.expect_err("unrepresentable capacity must panic");
    assert!(
        message
            .downcast_ref::<String>()
            .is_some_and(|s| s.contains("overflow"))
    );
    assert_eq!(observed, expected.get());
    let message = allocation.expect_err("refused entry block must panic");
    assert!(
        message
            .downcast_ref::<String>()
            .is_some_and(|s| s.contains("IndexSet::extend: allocation") && s.contains("flags="))
    );
    assert_eq!(drops.get(), 2);
    assert!(refused.is_empty());
}
