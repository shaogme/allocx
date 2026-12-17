use allocx_classes::{SizeClass, SizeClasses};
use allocx_core::{AllocError, AllocGoal, Allocate, LiveBlock, Release};
use allocx_route::{ByLayout, Fallback, FallbackPolicy, LayoutBounds};

struct FailingAllocator;

// SAFETY: This fixture only returns allocation errors and never creates live blocks.
unsafe impl Allocate for FailingAllocator {
    fn try_allocate(&self, _: AllocGoal) -> Result<LiveBlock, AllocError> {
        Err(AllocError::exhausted())
    }
}

// SAFETY: The failing allocator cannot create a pointer requiring release.
unsafe impl Release for FailingAllocator {
    unsafe fn release(&self, _: LiveBlock) {}
}

fn main() {
    let bounds = match LayoutBounds::try_new(8, 8) {
        Ok(bounds) => bounds,
        Err(_) => return,
    };
    let primary = FailingAllocator;
    let secondary = FailingAllocator;
    let _route = ByLayout::new(&primary, bounds, &secondary);
    let _fallback = Fallback::new(&primary, &secondary, FallbackPolicy::default());

    let mut class = FailingAllocator;
    let mut large = FailingAllocator;
    let _classes = SizeClasses::try_new(
        [SizeClass {
            slot_size: 8,
            slot_align: 8,
            allocator: &mut class,
        }],
        &mut large,
    );
}
