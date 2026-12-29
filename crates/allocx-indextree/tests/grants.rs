use core::{
    mem::{MaybeUninit, align_of},
    ptr::from_ref,
};

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::AllocError;
use allocx_indextree::{
    ExactOnly, Forest, GrantPolicy, Growth, InsertErrorKind,
    Position::{Before, LastChild, LastRoot},
    ReserveError, ReservePolicy,
};
use allocx_quota::{Quota, QuotaLimits, QuotaStats};
use allocx_slab::{Inline, Slab, SlabOptions};
use allocx_testkit::{GrantFault, GrantRecorder, ModelAllocator, ModelConfig};

#[repr(align(65536))]
struct Storage([MaybeUninit<u8>; 65536]);

#[derive(Debug)]
#[repr(align(64))]
struct Uncopyable(u64);

impl Storage {
    fn buddy(&mut self) -> Buddy<BufferSource<'_>, Inline64K> {
        let geometry = Geometry::try_new(
            BuddyOptions {
                root_order: 16,
                min_order: 4,
            },
            1,
        )
        .expect("valid fixture operation");
        Buddy::try_new_in(BufferSource::new(&mut self.0), geometry, Inline64K::new())
            .expect("valid fixture operation")
    }
}

fn model() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 8192,
        max_alignment: 64,
        max_metadata_records: 4,
    })
    .expect("valid fixture operation")
}

fn stride() -> usize {
    let endpoint = model();
    let mut forest = Forest::<u64, _>::new_in(&endpoint);
    forest
        .try_reserve_nodes_with(1, ReservePolicy::exact())
        .expect("valid fixture operation");
    forest.requested_bytes()
}

#[test]
fn bad_anchor_precedes_allocation_and_failed_growth_recovers_nonclone_value() {
    let allocator = model();
    let endpoint = GrantRecorder::<_, 1>::new(&allocator);
    let mut forest = Forest::new_in(&endpoint);
    let root = forest
        .try_insert_at(LastRoot, Uncopyable(10))
        .expect("valid fixture operation");
    let gone = forest
        .try_insert_at(LastChild(root), Uncopyable(11))
        .expect("valid fixture operation");
    assert_eq!(
        forest
            .remove_promote_children(gone)
            .expect("valid fixture operation")
            .0,
        11
    );
    assert!(forest.insertion_headroom() > 0);
    let before_wrong = endpoint.resizes();
    let wrong = forest
        .try_insert_at(Before(gone), Uncopyable(30))
        .expect_err("the operation must reject this fixture");
    assert!(matches!(wrong.kind(), InsertErrorKind::Missing(_)));
    assert_eq!(wrong.into_value().0, 30);
    assert_eq!(endpoint.resizes(), before_wrong);
    let children: Vec<_> = (0..forest.insertion_headroom())
        .map(|n| {
            forest
                .try_insert_at(LastChild(root), Uncopyable(20 + n as u64))
                .expect("valid fixture operation")
        })
        .collect();
    let old_ptr = from_ref(forest.get(root).expect("valid fixture operation"));
    assert_eq!(old_ptr.addr() % 64, 0);
    let request = forest.requested_bytes();
    let grant = forest.granted_bytes();
    let old_resizes = endpoint.resizes();
    assert_eq!(
        forest.try_reserve_nodes(usize::MAX),
        Err(ReserveError::CapacityOverflow)
    );
    endpoint.inject(GrantFault::Refuse(AllocError::exhausted()));
    let rejected = forest
        .try_insert_at(LastChild(root), Uncopyable(99))
        .expect_err("the operation must reject this fixture");
    assert_eq!(
        rejected.kind(),
        InsertErrorKind::Reserve(AllocError::exhausted().into())
    );
    assert_eq!(rejected.into_value().0, 99);
    assert_eq!(forest.get(root).expect("valid fixture operation").0, 10);
    assert_eq!(
        from_ref(forest.get(root).expect("valid fixture operation")),
        old_ptr
    );
    assert_eq!(
        forest
            .node(root)
            .expect("valid fixture operation")
            .children()
            .collect::<Vec<_>>(),
        children
    );
    assert_eq!(
        (forest.requested_bytes(), forest.granted_bytes()),
        (request, grant)
    );
    assert_eq!(forest.insertion_headroom(), 0);
    assert_eq!(endpoint.resizes(), old_resizes + 1);

    let added = forest
        .try_insert_at(LastChild(root), Uncopyable(99))
        .expect("valid fixture operation");
    assert_eq!(forest.get(added).expect("valid fixture operation").0, 99);
    assert_eq!(
        forest
            .node(added)
            .expect("valid fixture operation")
            .parent(),
        Some(root)
    );
    assert!(forest.get(gone).is_none());
    drop(forest);
    assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
}

#[test]
fn buddy_grants_and_renews_complete_slots_with_live_links_above_request() {
    let unit = stride();
    let mut backing = Storage([MaybeUninit::uninit(); 65536]);
    let buddy = backing.buddy();
    let endpoint = GrantRecorder::<_, 1>::new(&buddy);
    let mut forest = Forest::try_with_capacity_in(5, &endpoint).expect("valid fixture operation");
    let usable = forest.usable_slot_capacity();
    assert_eq!(forest.requested_bytes(), 5 * unit);
    assert!(usable > 5);
    assert_eq!(usable, forest.granted_bytes() / unit);
    let root = forest
        .try_insert_at(LastRoot, 0)
        .expect("valid fixture operation");
    let tail = (1..usable).fold(root, |parent, value| {
        forest
            .try_insert_at(LastChild(parent), value as u64)
            .expect("valid fixture operation")
    });
    assert_eq!(endpoint.resizes(), 0);
    let ptr = from_ref(forest.get(root).expect("valid fixture operation"));
    forest
        .try_reserve_nodes(3)
        .expect("valid fixture operation");
    assert_eq!(endpoint.resizes(), 1);
    assert_ne!(
        from_ref(forest.get(root).expect("valid fixture operation")),
        ptr
    );
    assert_eq!(
        forest
            .node(tail)
            .expect("valid fixture operation")
            .ancestors_including_self()
            .count(),
        usable
    );
    forest
        .make_root_last(tail)
        .expect("valid fixture operation");
    assert_eq!(forest.roots().collect::<Vec<_>>(), [root, tail]);
    assert!(forest.root_entries().map(|(key, _)| key).eq([root, tail]));
    assert_eq!(forest.erase_subtree(root), Ok(usable - 1));
    assert_eq!(forest.get(tail), Some(&((usable - 1) as u64)));
    assert_eq!(endpoint.resizes(), 1);
    drop(forest);
    assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
    assert_eq!(buddy.live_blocks(), 0);
}

#[test]
fn partial_slab_tails_and_separate_quota_axes_do_not_change_return_tickets() {
    let unit = stride();
    let mut backing = Storage([MaybeUninit::uninit(); 65536]);
    let buddy = backing.buddy();
    let slot_size = 2 * unit + 1;
    let slab = Slab::try_indexed_in(
        &buddy,
        SlabOptions {
            slot_size,
            slot_align: align_of::<u64>().max(align_of::<u32>()),
            slab_size: 512,
        },
        Inline::<1>::new(),
    )
    .expect("valid fixture operation");
    for (request_limit, access_limit) in [(unit, 8 * unit), (8 * unit, slot_size)] {
        let quota =
            Quota::with_access_limit(&slab, QuotaLimits::new(request_limit, 1), access_limit);
        let endpoint = GrantRecorder::<_, 1>::new(&quota);
        let mut forest =
            Forest::<u64, _>::try_with_capacity_in(1, &endpoint).expect("valid fixture operation");
        assert_eq!(
            (forest.requested_bytes(), forest.granted_bytes()),
            (unit, slot_size)
        );
        assert_eq!(forest.usable_slot_capacity(), 2);
        let root = forest
            .try_insert_at(LastRoot, 10)
            .expect("valid fixture operation");
        let child = forest
            .try_insert_at(LastChild(root), 20)
            .expect("valid fixture operation");
        assert_eq!(forest.insertion_headroom(), 0);
        assert_eq!(endpoint.resizes(), 0);
        let before = quota.stats();
        assert_eq!(before.live_accessible_bytes(), slot_size);
        assert_eq!(before.live_requested_bytes(), unit);
        let rejected = forest
            .try_insert_at(Before(child), 30)
            .expect_err("the operation must reject this fixture");
        assert_eq!(
            rejected.kind(),
            InsertErrorKind::Reserve(AllocError::quota_exceeded().into())
        );
        assert_eq!(rejected.into_value(), 30);
        assert_eq!(
            forest
                .node(root)
                .expect("valid fixture operation")
                .children()
                .collect::<Vec<_>>(),
            [child]
        );
        assert_eq!(quota.stats().live_requested_bytes(), unit);
        assert_eq!(quota.stats().live_accessible_bytes(), slot_size);
        drop(forest);
        assert_eq!(quota.stats(), QuotaStats::default());
        assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
    }
    drop(slab);
    assert_eq!(buddy.live_blocks(), 0);
}

#[test]
fn exact_and_bounded_modes_can_refuse_extra_authorization() {
    let mut backing = Storage([MaybeUninit::uninit(); 65536]);
    let buddy = backing.buddy();
    let endpoint = GrantRecorder::<_, 1>::new(&buddy);
    {
        let mut forest = Forest::<(), _>::try_with_capacity_in(1, ExactOnly::new(&endpoint))
            .expect("valid fixture operation");
        let exact = forest.requested_bytes();
        assert!(exact > 0, "zero-sized value still needs node metadata");
        assert_eq!(forest.granted_bytes(), exact);
        let id = forest
            .try_insert_at(LastRoot, ())
            .expect("valid fixture operation");
        assert_eq!(forest.get(id), Some(&()));
        assert_eq!(forest.insertion_headroom(), 0);
    }
    {
        let mut forest = Forest::<u64, _>::new_in(&endpoint);
        let unit = stride();
        let policy = ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: 1 });
        let failure = forest
            .try_insert_at_with_policy(LastRoot, 7, policy)
            .expect_err("the operation must reject this fixture");
        assert!(matches!(
            failure.kind(),
            InsertErrorKind::Reserve(ReserveError::GrantCeilingTooSmall { .. })
        ));
        assert_eq!(failure.into_value(), 7);
        assert_eq!(forest.len(), 0);
        let cap = unit + 1;
        let policy = ReservePolicy::new(Growth::Minimum, GrantPolicy::Bounded { max_bytes: cap });
        forest
            .try_reserve_nodes_with(1, policy)
            .expect("valid fixture operation");
        assert_eq!(forest.requested_bytes(), unit);
        let grant = forest.granted_bytes();
        assert!((unit..=cap).contains(&grant));
        assert_eq!(forest.usable_slot_capacity(), 1);
        forest
            .try_reserve_nodes_with(1, ReservePolicy::exact())
            .expect("valid fixture operation");
        assert_eq!(
            forest.granted_bytes(),
            grant,
            "no-op never reissues the old ticket"
        );
    }
    assert_eq!((endpoint.live(), endpoint.mismatches()), (0, 0));
    assert_eq!(buddy.live_blocks(), 0);
}
