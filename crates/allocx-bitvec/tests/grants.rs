use allocx_bitvec::{BitVec, ExactOnly, GrantPolicy, Growth, ReservePolicy};
use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::{AllocError, TryFromIterIn};
use allocx_quota::{Quota, QuotaLimits};
use allocx_slab::{Inline, Slab, SlabOptions};
use allocx_testkit::{GrantFault, GrantRecorder};
use core::{
    mem::{MaybeUninit, align_of, size_of},
    ptr::NonNull,
};

#[cfg(all(
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
use allocx_quota::{ShardedQuota, Watermarks};

const W: usize = usize::BITS as usize;
const S: usize = size_of::<usize>();

#[repr(align(65536))]
struct Store([MaybeUninit<u8>; 65536]);

impl Store {
    fn new() -> Self {
        Self([MaybeUninit::new(0xe7); 65536])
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
fn real_slab_fragmented_tail_failure_and_exact_release() {
    let mut store = Store::new();
    let buddy = store.buddy();
    let size = 3 * S + S / 2 + 1;
    let slab = Slab::try_indexed_in(
        &buddy,
        SlabOptions {
            slot_size: size,
            slot_align: align_of::<usize>(),
            slab_size: 256,
        },
        Inline::<1>::new(),
    )
    .expect("slab");
    let a = GrantRecorder::<_, 1>::new(&slab);
    {
        let mut v = BitVec::try_with_capacity_bits_in(2 * W, &a).expect("first request");
        assert_eq!(
            [
                v.requested_bytes(),
                v.granted_bytes(),
                v.usable_capacity_bits()
            ],
            [2 * S, size, 3 * W]
        );
        for i in 0..3 * W {
            v.try_push_reserved(i == 2 * W).expect("whole granted word");
        }
        assert_eq!(v.ones().collect::<Vec<_>>(), [2 * W]);
        assert_eq!(a.resizes(), 0);
        assert_eq!(v.try_push_reserved(true), Err(true));
        a.inject(GrantFault::Refuse(AllocError::exhausted()));
        let err = v.try_push(false).expect_err("fourth word denied");
        assert!(!err.into_value());
        assert_eq!(
            [v.len(), v.requested_bytes(), v.granted_bytes()],
            [3 * W, 2 * S, size]
        );
        v.try_shrink_to_exact_words()
            .expect("same slot: larger request, narrower grant");
        assert_eq!((v.requested_bytes(), v.granted_bytes()), (3 * S, 3 * S));
        assert_eq!(v.ones().collect::<Vec<_>>(), [2 * W]);
    }
    assert_eq!((a.live(), a.mismatches()), (0, 0));
    let exact = BitVec::try_with_capacity_bits_in(2 * W, ExactOnly::new(&a)).expect("exact");
    assert_eq!(
        (exact.requested_bytes(), exact.granted_bytes()),
        (2 * S, 2 * S)
    );
    drop(exact);
    let mut bounded = BitVec::new_in(&a);
    bounded
        .try_reserve_bits_with(
            2 * W,
            ReservePolicy::new(
                Growth::Minimum,
                GrantPolicy::Bounded {
                    max_bytes: 2 * S + 1,
                },
            ),
        )
        .expect("bound");
    assert_eq!(bounded.granted_bytes(), 2 * S + 1);
    assert_eq!(bounded.usable_capacity_bits(), 2 * W);
    drop(bounded);
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}

#[test]
fn buddy_relocation_preserves_words_above_exact_request() {
    let mut store = Store::new();
    let buddy = store.buddy();
    let endpoint = GrantRecorder::<_, 1>::new(&buddy);
    let mut bits = BitVec::try_with_capacity_bits_in(3 * W, &endpoint).expect("buddy");
    assert_eq!(bits.requested_capacity_bits(), 3 * W);
    let before = bits.usable_capacity_bits();
    assert!(before > 3 * W);
    bits.try_resize_bits(before, false, ReservePolicy::grow())
        .expect("live");
    bits.replace_bit(before - 1, true).expect("granted bit");
    bits.try_push(true).expect("move");
    assert_eq!(bits.ones().collect::<Vec<_>>(), [before - 1, before]);
    assert_eq!(endpoint.resizes(), 1);
    drop(bits);
    assert_eq!(
        [endpoint.live(), endpoint.mismatches(), buddy.live_blocks()],
        [0, 0, 0]
    );
}

#[test]
fn self_copy_after_buddy_refusal_and_movement_reads_above_original_request() {
    let mut store = Store::new();
    // The first left-hand split of this one-root, root-aligned fixture starts here.
    let base = NonNull::from(&mut store.0[0]).cast::<u8>();
    let buddy = store.buddy();
    let endpoint = GrantRecorder::<_, 1>::new(&buddy);
    let mut bits = BitVec::try_with_capacity_bits_in(3 * W, &endpoint).expect("buddy slack");
    let cap = bits.usable_capacity_bits();
    let n = cap - 1;
    bits.try_resize_bits(n, false, ReservePolicy::exact())
        .expect("initialize granted prefix");
    bits.replace_bit(n - 1, true).expect("beyond request");
    let request = bits.allocation_request().expect("original ticket");
    let grant = bits.granted_bytes();
    assert!(endpoint.recognizes(base, request, grant));
    endpoint.inject(GrantFault::Refuse(AllocError::exhausted()));
    assert!(
        bits.try_extend_from_within(n - W..n, ReservePolicy::known())
            .is_err()
    );
    assert!(endpoint.recognizes(base, request, grant));
    assert_eq!(bits.ones().collect::<Vec<_>>(), [n - 1]);
    bits.try_extend_from_within(n - W..n, ReservePolicy::known())
        .expect("moving renewal");
    assert_eq!(endpoint.generation(), 2);
    assert!(!endpoint.recognizes(
        base,
        bits.allocation_request().expect("new ticket"),
        bits.granted_bytes()
    ));
    assert_eq!(bits.ones().collect::<Vec<_>>(), [n - 1, n + W - 1]);
    drop(bits);
    assert_eq!(
        [endpoint.live(), endpoint.mismatches(), buddy.live_blocks()],
        [0, 0, 0]
    );
}

#[cfg(all(
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
#[test]
fn sharded_quota_keeps_independent_request_and_access_counts() {
    let mut store = Store::new();
    let buddy = store.buddy();
    let quota = ShardedQuota::<_, 2>::try_with_access_limit(
        &buddy,
        QuotaLimits::new(3 * S, 1),
        Watermarks::global(),
        4 * S,
    )
    .expect("limits");
    let mut bits = BitVec::try_with_capacity_bits_in(3 * W, &quota).expect("issue");
    let cap = bits.usable_capacity_bits();
    assert_eq!(cap, 4 * W);
    bits.try_resize_bits(3 * W, true, ReservePolicy::grow())
        .expect("initial request");
    bits.try_extend_from_within(W..2 * W, ReservePolicy::exact())
        .expect("uses only the existing grant");
    let snap = quota.try_access_snapshot().expect("quiescent");
    assert_eq!(
        (
            snap.quota().live_requested_bytes(),
            snap.live_accessible_bytes()
        ),
        (3 * S, 4 * S)
    );
    assert!(bits.try_shrink_to_exact_words().is_err());
    assert!(
        bits.try_extend_from_within(0..1, ReservePolicy::exact())
            .is_err()
    );
    assert_eq!(
        bits.try_push(true).expect_err("quota").error(),
        AllocError::quota_exceeded().into()
    );
    assert_eq!(bits.count_ones(), cap);
    assert_eq!(
        quota
            .try_access_snapshot()
            .expect("snapshot")
            .live_accessible_bytes(),
        4 * S
    );
    drop(bits);
    assert_eq!(
        quota
            .try_access_snapshot()
            .expect("empty")
            .live_accessible_bytes(),
        0
    );
}

#[test]
fn recover_build_distinguishes_preflight_from_partial_and_leaves_tail() {
    let mut store = Store::new();
    let buddy = store.buddy();
    let endpoint = GrantRecorder::<_, 1>::new(&buddy);
    endpoint.inject(GrantFault::Refuse(AllocError::exhausted()));
    let e =
        BitVec::try_from_iter_with_reserve_in([true, false], 2, ReservePolicy::exact(), &endpoint)
            .expect_err("explicit preflight");
    let parts = e.into_parts();
    assert_eq!(parts.failed, None);
    assert_eq!(parts.remaining.collect::<Vec<_>>(), [true, false]);
    assert!(parts.partial.is_empty());
    let limited = Quota::new(&buddy, QuotaLimits::new(4 * S, 1));
    let seq = (0..4 * W + 3).map(|i| i % 2 == 0);
    let e = BitVec::try_from_iter_in(seq, &limited)
        .expect_err("next issuance denied")
        .into_parts();
    assert_eq!(e.partial.len(), 4 * W);
    assert_eq!(e.failed, Some(true));
    assert_eq!(e.remaining.collect::<Vec<_>>(), [false, true]);
}

#[cfg(feature = "serde")]
#[test]
fn decode_uses_the_target_grant_and_a_short_sink_does_not_change_the_source() {
    use allocx_bitvec::BitVecDeserializeSeed;
    use serde::de::DeserializeSeed;
    use serde_json::{Deserializer, to_vec, to_writer};

    let mut store = Store::new();
    let buddy = store.buddy();
    let slab = Slab::try_indexed_in(
        &buddy,
        SlabOptions {
            slot_size: 9 * S + 1,
            slot_align: align_of::<usize>(),
            slab_size: 1024,
        },
        Inline::<1>::new(),
    )
    .expect("slab");
    let a = GrantRecorder::<_, 2>::new(&slab);
    let raw = b"[1,9,[165,1]]";
    let v = BitVecDeserializeSeed::bounded(&a, 9)
        .deserialize(&mut Deserializer::from_slice(raw))
        .expect("granted");
    let exact = BitVecDeserializeSeed::bounded(ExactOnly::new(&a), 9)
        .deserialize(&mut Deserializer::from_slice(raw))
        .expect("exact");
    assert_eq!(v.requested_bytes(), exact.requested_bytes());
    assert_eq!(exact.granted_bytes(), exact.requested_bytes());
    assert!(v.granted_bytes() > exact.granted_bytes());
    assert!(v.iter().eq(exact.iter()));
    let mut prefix = [0; 6];
    assert!(to_writer(prefix.as_mut_slice(), &v).is_err());
    assert_eq!(prefix, raw[..6]);
    assert_eq!(to_vec(&v).expect("source remains readable"), raw);
    drop((v, exact));
    assert_eq!((a.live(), a.mismatches()), (0, 0));
}
