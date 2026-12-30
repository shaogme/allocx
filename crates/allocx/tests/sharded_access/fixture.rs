use core::{alloc::Layout, mem::MaybeUninit};

use allocx::{
    buddy::{Buddy, BuddyOptions, Geometry, Inline64K},
    buffer::BufferSource,
    core::{AllocGoal, AllocRequest, OwnedBlock, Release, ResizeRange},
    quota::{QuotaLimits, ShardedQuota, Watermarks},
    slab::SlabOptions,
};

pub(crate) struct Fixture;

#[repr(align(65536))]
pub(crate) struct Storage([MaybeUninit<u8>; 65536]);

impl Storage {
    pub(crate) fn new() -> Self {
        Self([MaybeUninit::uninit(); 65536])
    }

    #[cfg(feature = "sharded-allocator")]
    pub(crate) fn base_addr(&self) -> usize {
        self.0.as_ptr().addr()
    }

    pub(crate) fn buddy(&mut self) -> Buddy<BufferSource<'_>, Inline64K> {
        let options = BuddyOptions {
            root_order: 16,
            min_order: 4,
        };
        Buddy::try_new_in(
            BufferSource::new(&mut self.0),
            Geometry::try_new(options, 1).expect("one root"),
            Inline64K::new(),
        )
        .expect("aligned backing")
    }
}

impl Fixture {
    pub(crate) fn slot_size() -> SlabOptions {
        SlabOptions {
            slot_size: 25,
            slot_align: 8,
            slab_size: 64,
        }
    }

    pub(crate) fn row_request(count: usize) -> AllocRequest {
        AllocRequest::try_new(Layout::array::<[u64; 3]>(count).expect("rows")).expect("nonempty")
    }

    pub(crate) fn goal(bytes: usize, ceiling: usize) -> AllocGoal {
        Self::aligned(bytes, ceiling, 8)
    }

    pub(crate) fn aligned(bytes: usize, ceiling: usize, align: usize) -> AllocGoal {
        let request = AllocRequest::try_new(Layout::from_size_align(bytes, align).expect("layout"))
            .expect("nonempty");
        request.with_ceiling(ceiling).expect("ceiling")
    }

    pub(crate) fn mark(source_offset: usize, destination_offset: usize, len: usize) -> ResizeRange {
        ResizeRange {
            source_offset,
            destination_offset,
            len,
        }
    }

    pub(crate) fn root<A: Release>(
        inner: A,
        limits: QuotaLimits,
        access: usize,
    ) -> ShardedQuota<A, 2, 1> {
        let marks = Watermarks::new(QuotaLimits::new(0, 0), limits);
        ShardedQuota::<_, 2>::try_with_access_limit(inner, limits, marks, access).expect("domain")
    }

    pub(crate) fn balances<A: Release, const E: usize>(
        q: &ShardedQuota<A, 2, E>,
        r: usize,
        g: usize,
        k: usize,
    ) {
        let s = q.try_access_snapshot().expect("quiescent");
        assert_eq!(s.quota().live_requested_bytes(), r);
        assert_eq!(s.quota().live_blocks(), k);
        assert_eq!(s.live_accessible_bytes(), g);
        assert_eq!(s.access_limit(), q.access_limit());
    }

    pub(crate) fn issue<A: Release>(a: A, goal: AllocGoal) -> OwnedBlock<A> {
        OwnedBlock::try_new_in(goal, a).unwrap_or_else(|(e, _)| panic!("issue: {e}"))
    }
}
