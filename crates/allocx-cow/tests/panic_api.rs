#![cfg(feature = "panic-api")]

use allocx_bench::HostSystem;
use allocx_cow::Cow;
use allocx_testkit::FaultInjectingAllocator;
use core::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind};

#[test]
fn refused_promotion_keeps_the_borrow_and_success_promotes_once() {
    let endpoint = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let mut text = Cow::borrowed("two", &endpoint);
    let failure = catch_unwind(AssertUnwindSafe(|| {
        let _ = text.to_mut();
    }))
    .expect_err("the first materialization is refused");
    let message = failure.downcast_ref::<String>().expect("diagnostic text");
    assert!(message.contains("Cow::to_mut"));
    assert!(message.contains("first=exhausted"));
    assert!(!message.contains("two"));
    assert!(text.is_borrowed());
    assert_eq!(text.as_ref(), "two");
    let ptr = text.to_mut().as_str().as_ptr();
    assert_eq!(text.to_mut().as_str().as_ptr(), ptr);
    assert!(text.is_owned());
    assert_eq!(endpoint.requests_seen(), 2);
}
