use std::ptr::NonNull;

use allocx::{
    core::{AllocError, AllocRequest, Allocate, Release, Trim, TrimError, TrimReport},
    quota::{Quota, QuotaLane, ShardedQuota},
    stats::{AtomicStats, Stats, StatsLane},
};

struct Leaf;

// SAFETY: No successful allocations.
unsafe impl Allocate for Leaf {
    fn try_allocate(&self, _: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        Err(AllocError::exhausted())
    }
}

// SAFETY: No live blocks.
unsafe impl Release for Leaf {
    unsafe fn release(&self, _: NonNull<u8>, _: AllocRequest) {}
}

// SAFETY: No storage is reclaimed.
unsafe impl Trim for Leaf {
    fn try_trim(&mut self, _: usize) -> Result<TrimReport, TrimError> {
        Ok(TrimReport::new(0, 0))
    }
}

fn assert_shared<T: Sync>() {}

fn assert_trim<T: Trim>() {}

fn escape(root: &ShardedQuota<Leaf, 2>) -> QuotaLane<'static, Leaf, 2> {
    root.lane(0).expect("lane")
}

fn main() {
    assert_shared::<Quota<Leaf>>();
    assert_shared::<Stats<Leaf>>();
    assert_shared::<ShardedQuota<Stats<Leaf>, 2>>();
    assert_shared::<AtomicStats<Quota<Leaf>, 2>>();
    assert_trim::<QuotaLane<'static, Leaf, 2>>();
    assert_trim::<StatsLane<'static, &'static mut Leaf, 2>>();
}
