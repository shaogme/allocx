#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_hash::HashMap;
use allocx_testkit::FaultInjectingAllocator;
use core::{
    cell::Cell,
    hash::BuildHasherDefault,
    num::NonZeroUsize,
    sync::atomic::{AtomicU32, Ordering},
};
use std::{
    hash::DefaultHasher,
    panic::{AssertUnwindSafe, catch_unwind, set_hook, take_hook},
    sync::Arc,
};

// Own a separate test binary so the hook does not race other cases.
#[test]
fn public_lazy_entry_is_the_report_site_and_caller() {
    let seen = Arc::new(AtomicU32::new(0));
    let observed = seen.clone();
    let previous = take_hook();
    set_hook(Box::new(move |info| {
        if let Some(location) = info.location()
            && location.file() == file!()
        {
            observed.store(location.line(), Ordering::Relaxed);
        }
    }));
    let expected = Cell::new(0);
    let calls = Cell::new(0);
    let failure = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let mut map = HashMap::<u64, u32, _, _>::with_hasher_in(
        BuildHasherDefault::<DefaultHasher>::default(),
        &failure,
    );
    let error = catch_unwind(AssertUnwindSafe(|| {
        let entry = map.entry(9);
        expected.set(line!() + 1);
        entry.or_insert_with(|| {
            calls.set(calls.get() + 1);
            4
        });
    }));
    set_hook(previous);
    let error = error.expect_err("injected failure");
    let message = error.downcast_ref::<String>().expect("formatted report");
    assert!(message.contains("HashMap::Entry::or_insert_with: allocation"));
    assert_eq!(calls.get(), 1);
    assert_eq!(failure.requests_seen(), 1);
    assert_eq!(seen.load(Ordering::Relaxed), expected.get());
}
