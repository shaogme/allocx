use allocx_core::{AllocError, AllocGoal, Allocate, Inspect, LiveBlock, Release, Trim};
use allocx_quota::{Quota, QuotaLimits};

struct BasicAllocator;

// SAFETY: This fixture never creates a live block because every allocation fails without changes.
unsafe impl Allocate for BasicAllocator {
    fn try_allocate(&self, _: AllocGoal) -> Result<LiveBlock, AllocError> {
        Err(AllocError::exhausted())
    }
}

// SAFETY: The fixture cannot create a pointer for which release preconditions can hold.
unsafe impl Release for BasicAllocator {
    unsafe fn release(&self, _: LiveBlock) {}
}

fn requires_trim<T: Trim>() {}

fn requires_inspect<T: Inspect>() {}

fn main() {
    requires_trim::<&BasicAllocator>();
    requires_inspect::<Quota<BasicAllocator>>();
    let _quota = Quota::new(BasicAllocator, QuotaLimits::new(8, 1));
}
