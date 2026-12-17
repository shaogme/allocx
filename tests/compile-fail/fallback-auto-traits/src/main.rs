use allocx_core::{AllocError, AllocGoal, Allocate, LiveBlock, Release};
use allocx_route::{Fallback, FallbackPolicy};
use allocx_sync::SpinLock;

struct Backend;

// SAFETY: This fixture always fails and never creates a live allocation.
unsafe impl Allocate for Backend {
    fn try_allocate(&self, _: AllocGoal) -> Result<LiveBlock, AllocError> {
        Err(AllocError::exhausted())
    }
}

// SAFETY: The fixture never returns a pointer that could be released.
unsafe impl Release for Backend {
    unsafe fn release(&self, _: LiveBlock) {}
}

fn assert_sync<T: Sync>() {}

fn main() {
    type Route = Fallback<Backend, Backend>;
    let _policy = FallbackPolicy::default();
    assert_sync::<SpinLock<Route>>();
    assert_sync::<Route>();
}
