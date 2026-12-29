use core::mem::{MaybeUninit, align_of};

use allocx_bench::HostSystem;
use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::AllocError;
use allocx_graph::{DiGraph, LinkErrorKind, ReservePolicy};
use allocx_quota::{Quota, QuotaLimits};
use allocx_slab::{Inline, Slab, SlabOptions};
use allocx_testkit::GrantRecorder;

#[repr(align(65536))]
struct Storage([MaybeUninit<u8>; 65536]);

impl Storage {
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
        .expect("single 64 KiB root");
        Buddy::try_new_in(BufferSource::new(&mut self.0), geometry, Inline64K::new())
            .expect("provided root")
    }
}

fn edge_stride() -> usize {
    let mut graph = DiGraph::<(), [u64; 3], _, _>::with_allocators(HostSystem, HostSystem);
    graph
        .try_reserve_edges_with(1, ReservePolicy::exact())
        .expect("one slot");
    graph.edge_storage().requested_bytes
}

#[test]
fn buddy_uses_full_edges_in_its_grant_and_quota_rejects_each_axis_independently() {
    let stride = edge_stride();
    let count = 5;
    let need = stride * count;
    let granted = need.next_power_of_two();
    let mut storage = Storage::new();
    let buddy = storage.buddy();
    for (request_limit, access_limit) in [(need, 8192), (8192, granted)] {
        let quota =
            Quota::with_access_limit(&buddy, QuotaLimits::new(request_limit, 1), access_limit);
        let edges = GrantRecorder::<_, 1>::new(&quota);
        let mut graph = DiGraph::with_allocators(HostSystem, &edges);
        graph
            .try_reserve_edges_with(count, ReservePolicy::known())
            .expect("granted slots");
        let current = graph.edge_storage();
        assert_eq!(current.requested_bytes, need);
        assert_eq!(current.granted_bytes, granted);
        assert!(current.usable_slots > count);
        let a = graph.try_add_node(()).expect("node");
        let b = graph.try_add_node(()).expect("node");
        let keys: Vec<_> = (0..current.usable_slots)
            .map(|n| {
                graph
                    .try_link(a, b, [n as u64; 3])
                    .expect("no issuance needed")
            })
            .collect();
        let before = graph.edge_storage();
        let usage = quota.stats();
        assert_eq!(usage.live_requested_bytes(), need);
        assert_eq!(usage.live_accessible_bytes(), granted);
        assert_eq!((edges.generation(), edges.resizes()), (1, 0));
        let failure = graph
            .try_link_with_policy(a, b, [99; 3], ReservePolicy::known())
            .expect_err("quota refuses one extra complete slot");
        assert_eq!(
            failure.kind(),
            LinkErrorKind::Reserve(AllocError::quota_exceeded().into())
        );
        assert_eq!(failure.into_value(), [99; 3]);
        assert_eq!(quota.stats(), usage);
        assert_eq!(graph.edge_storage(), before);
        assert_eq!(graph.outgoing_count(a), Some(keys.len()));
        assert_eq!(graph.incoming_count(b), Some(keys.len()));
        for (n, id) in keys.into_iter().enumerate() {
            assert_eq!(graph.edge(id), Some(&[n as u64; 3]));
        }
        drop(graph);
        assert_eq!((edges.live(), edges.mismatches()), (0, 0));
        assert_eq!(quota.stats().live_blocks(), 0);
        assert_eq!(buddy.live_blocks(), 0);
    }
}

#[test]
fn slab_tail_bytes_do_not_create_half_an_edge_record_or_change_release() {
    let stride = edge_stride();
    let mut storage = Storage::new();
    let buddy = storage.buddy();
    let slab = Slab::try_indexed_in(
        &buddy,
        SlabOptions {
            slot_size: 2 * stride + 1,
            slot_align: align_of::<u64>().max(align_of::<u32>()),
            slab_size: 1024,
        },
        Inline::<1>::new(),
    )
    .expect("slab");
    let edges = GrantRecorder::<_, 1>::new(&slab);
    let mut graph = DiGraph::with_allocators(HostSystem, &edges);
    graph
        .try_reserve_edges_with(1, ReservePolicy::known())
        .expect("prime");
    let a = graph.try_add_node(()).expect("node");
    let first = graph.try_link(a, a, [1_u64; 3]).expect("first slot");
    let second = graph.try_link(a, a, [2_u64; 3]).expect("whole extra slot");
    let before = graph.edge_storage();
    assert_eq!(
        (before.requested_bytes, before.granted_bytes),
        (stride, 2 * stride + 1)
    );
    assert_eq!((before.usable_slots, before.insertion_headroom), (2, 0));
    assert_eq!(edges.resizes(), 0);
    let failure = graph
        .try_link_with_policy(a, a, [3_u64; 3], ReservePolicy::known())
        .expect_err("third will not fit");
    assert_eq!(
        failure.kind(),
        LinkErrorKind::Reserve(AllocError::unsupported_layout().into())
    );
    assert_eq!(failure.into_value(), [3; 3]);
    assert_eq!(graph.edge_storage(), before);
    assert_eq!(
        (graph.unlink(first), graph.unlink(second)),
        (Some([1; 3]), Some([2; 3]))
    );
    drop(graph);
    assert_eq!((edges.live(), edges.mismatches()), (0, 0));
}
