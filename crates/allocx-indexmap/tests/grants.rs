use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::AllocError;
use allocx_indexmap::{ExactOnly, GrantPolicy, Growth, IndexMap, ReserveError, ReservePolicy};
use allocx_quota::{Quota, QuotaLimits};
use allocx_slab::{Inline, Slab, SlabOptions};
use allocx_testkit::GrantRecorder;
use core::{
    hash::BuildHasherDefault,
    mem::{MaybeUninit, size_of},
    ptr::from_ref,
};
use std::hash::DefaultHasher;

type Build = BuildHasherDefault<DefaultHasher>;

const DIRECTORY16: usize = 16 * (1 + size_of::<usize>());
const ROW: usize = 3 * size_of::<u64>();

#[repr(align(65536))]
struct Backing([MaybeUninit<u8>; 65536]);

impl Backing {
    fn new() -> Self {
        Self([MaybeUninit::uninit(); 65536])
    }

    fn buddy(&mut self) -> Buddy<BufferSource<'_>, Inline64K> {
        let geometry = Geometry::try_new(
            BuddyOptions {
                root_order: 16,
                min_order: 4,
            },
            1,
        )
        .expect("geometry");
        Buddy::try_new_in(BufferSource::new(&mut self.0), geometry, Inline64K::new())
            .expect("buddy")
    }
}

#[test]
fn real_buddy_uses_complete_granted_entries_beyond_the_request() {
    let mut backing = Backing::new();
    let buddy = backing.buddy();
    let gate = GrantRecorder::<_, 8>::new(&buddy);
    let mut map = IndexMap::with_hasher_in(Build::default(), &gate);
    for i in 0..5_u64 {
        map.try_insert(i, i + 1)
            .expect("5th uses spare buddy bytes");
    }
    let s = map.storage_stats();
    assert_eq!(
        [
            s.entry_requested_bytes,
            s.entry_granted_bytes,
            s.entry_slots
        ],
        [4 * ROW, 128, 5]
    );
    assert_eq!(
        [s.directory_bytes, s.directory_slots, gate.resizes()],
        [DIRECTORY16, 16, 0]
    );
    map.try_insert(5, 6)
        .expect("resize copies the fifth value too");
    assert_eq!(gate.resizes(), 1);
    assert_eq!(map.get_at(4), Some((&4, &5)));
    drop(map);
    assert_eq!((gate.live(), gate.mismatches()), (0, 0));

    let exact = ExactOnly::new(&gate);
    let mut map = IndexMap::with_hasher_in(Build::default(), exact);
    for i in 0..5_u64 {
        map.try_insert(i, i + 1).expect("exact control");
    }
    let s = map.storage_stats();
    assert_eq!(
        (s.entry_requested_bytes, s.entry_granted_bytes),
        (8 * ROW, 8 * ROW)
    );
    assert_eq!(gate.resizes(), 2);
    drop(map);
    assert_eq!(
        [gate.live(), gate.mismatches(), buddy.live_blocks()],
        [0, 0, 0]
    );
}

#[test]
fn slab_same_slot_renews_and_partial_authorization_is_not_a_complete_row() {
    let mut backing = Backing::new();
    let buddy = backing.buddy();
    let slab = Slab::try_indexed_in(
        &buddy,
        SlabOptions {
            slot_size: 255,
            slot_align: 8,
            slab_size: 4096,
        },
        Inline::<1>::new(),
    )
    .expect("Slab supports both layout requests");
    let gate = GrantRecorder::<_, 4>::new(&slab);
    let mut m = IndexMap::with_hasher_in(Build::default(), &gate);
    let bound = ReservePolicy::new(
        Growth::Minimum,
        GrantPolicy::Bounded {
            max_bytes: 5 * ROW - 1,
        },
    );
    m.try_reserve_with(4, bound)
        .expect("real partial last slot");
    assert_eq!(m.storage_stats().entry_granted_bytes, 5 * ROW - 1);
    assert_eq!(m.insertion_capacity(), 4);
    for i in 0..4_u64 {
        m.try_insert(i, 20 + i)
            .expect("within authorized complete slots");
    }
    let before = from_ref(m.get_at(0).expect("first").1);
    let invalid = ReservePolicy::new(
        Growth::Minimum,
        GrantPolicy::Bounded {
            max_bytes: 5 * ROW - 1,
        },
    );
    assert!(matches!(
        m.try_insert_with(4, 24, invalid)
            .expect_err("below next minimum")
            .error(),
        ReserveError::GrantCeilingTooSmall { .. }
    ));
    assert_eq!(m.storage_stats().entry_requested_bytes, 4 * ROW);
    m.try_insert_with(4, 24, ReservePolicy::exact())
        .expect("same slot rebinds a larger request");
    assert_eq!(
        from_ref(m.get_at(0).expect("same address after reborrowing").1),
        before
    );
    assert_eq!(
        (
            m.storage_stats().entry_requested_bytes,
            m.storage_stats().entry_granted_bytes
        ),
        (5 * ROW, 5 * ROW)
    );
    assert_eq!(gate.resizes(), 1);
    drop(m);
    assert_eq!((gate.live(), gate.mismatches()), (0, 0));
}

#[test]
fn a_quota_refusing_the_entry_renewal_rolls_back_the_new_directory() {
    let mut backing = Backing::new();
    let buddy = backing.buddy();
    // Enough for old directory + candidate (twice its logical size) and
    // the old entries, but not for the final new logical entry request.
    let access = 3 * DIRECTORY16 + 14 * ROW;
    let quota = Quota::with_access_limit(&buddy, QuotaLimits::new(4096, 4), access);
    let gate = GrantRecorder::<_, 8>::new(&quota);
    let mut m =
        IndexMap::try_with_capacity_and_hasher_in(14, Build::default(), &gate).expect("initial");
    for i in 0..14_u64 {
        m.try_insert(i, i * 2).expect("fit both initial blocks");
    }
    let old = quota.stats();
    let storage = m.storage_stats();
    let changes = gate.generation();
    let error = m.try_insert(14, 28).expect_err("access ceiling");
    assert_eq!(error.error(), AllocError::quota_exceeded().into());
    assert_eq!(error.into_value(), (14, 28));
    let after = quota.stats();
    assert_eq!(
        gate.generation() - changes,
        1,
        "candidate succeeded; entries did not"
    );
    assert_eq!(after.live_accessible_bytes(), old.live_accessible_bytes());
    assert_eq!(after.live_requested_bytes(), old.live_requested_bytes());
    assert_eq!(after.live_blocks(), old.live_blocks());
    assert_eq!(m.storage_stats(), storage);
    assert!(
        m.iter()
            .map(|(&k, &v)| (k, v))
            .eq((0..14).map(|i| (i, i * 2)))
    );
    drop(m);
    let drained = quota.stats();
    assert_eq!(
        [
            drained.live_blocks(),
            drained.live_requested_bytes(),
            drained.live_accessible_bytes()
        ],
        [0, 0, 0]
    );
    assert_eq!(
        [gate.live(), gate.mismatches(), buddy.live_blocks()],
        [0, 0, 0]
    );
}

#[test]
fn shrink_fit_relinquishes_incomplete_grant_without_changing_request_or_data() {
    let mut backing = Backing::new();
    let buddy = backing.buddy();
    let slab = Slab::try_indexed_in(
        &buddy,
        SlabOptions {
            slot_size: 255,
            slot_align: 8,
            slab_size: 4096,
        },
        Inline::<1>::new(),
    )
    .expect("Slab storage");
    let gate = GrantRecorder::<_, 4>::new(&slab);
    let mut map = IndexMap::with_hasher_in(Build::default(), &gate);
    map.try_reserve_with(
        4,
        ReservePolicy::new(
            Growth::Minimum,
            GrantPolicy::Bounded {
                max_bytes: 5 * ROW - 1,
            },
        ),
    )
    .expect("partial last slot");
    for key in 0_u64..4 {
        map.try_insert(key, key + 1).expect("reserved");
    }
    let before = map.storage_stats();
    let old = from_ref(map.get_at(0).expect("first").1);
    assert_eq!(before.entry_slots, 4);
    assert_eq!(before.entry_granted_bytes, 5 * ROW - 1);
    map.try_shrink_to_fit().expect("same class exact reissue");
    let after = map.storage_stats();
    assert_eq!(after.entry_requested_bytes, before.entry_requested_bytes);
    assert_eq!(after.entry_granted_bytes, before.entry_requested_bytes);
    assert_eq!(after.directory_slots, before.directory_slots);
    assert_eq!(from_ref(map.get_at(0).expect("renewed").1), old);
    assert_eq!(gate.resizes(), 1);
    assert!(
        map.iter()
            .map(|(&k, &v)| (k, v))
            .eq((0..4).map(|k| (k, k + 1)))
    );
    drop(map);
    assert_eq!((gate.live(), gate.mismatches()), (0, 0));
}
