use core::ptr::NonNull;

use allocx_core::{AllocError, AllocRequest, Allocate, Release};
use allocx_route::{Fallback, FallbackPolicy};
use allocx_sync::SpinLock;

struct Backend;

// SAFETY: This fixture always fails and never creates a live allocation.
unsafe impl Allocate for Backend {
    fn try_allocate(&self, _request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        Err(AllocError::exhausted())
    }
}

// SAFETY: The fixture never returns a pointer that could be released.
unsafe impl Release for Backend {
    unsafe fn release(&self, _pointer: NonNull<u8>, _request: AllocRequest) {}
}

fn assert_sync<T: Sync>() {}

fn main() {
    type Route = Fallback<Backend, Backend>;
    let _policy = FallbackPolicy::default();
    assert_sync::<SpinLock<Route>>();
    assert_sync::<Route>();
}
