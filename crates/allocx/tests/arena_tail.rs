#![cfg(feature = "bootstrap")]

use core::{
    alloc::Layout,
    cell::Cell,
    mem::{MaybeUninit, forget, size_of},
};
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx::{
    arena::{Arena, ArenaResetError, Bump, ScopeOutcome, TailPolicy, TailReclaim, TailResize},
    buffer::BufferSource,
    core::{
        AllocError, AllocRequest, Allocate, Domain, InspectOutput, LiveBlock, Release,
        ReserveError, Trim, TrimReport,
    },
    scratch::try_with_vec,
    source::SourceOutcome,
    vec::{ReservePolicy, Vec},
};

#[cfg(all(feature = "quota", feature = "stats"))]
use allocx::{
    quota::{Quota, QuotaLimits},
    stats::Stats,
};

#[cfg(all(feature = "string", feature = "deque"))]
use allocx::{deque::VecDeque, string::String};

#[repr(align(64))]
struct Memory([MaybeUninit<u8>; 2048]);

fn memory() -> Memory {
    Memory([MaybeUninit::uninit(); 2048])
}

fn request(n: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(n, 4).expect("layout")).expect("size")
}

fn single<P: TailPolicy>(
    memory: &mut Memory,
    bytes: usize,
    policy: P,
) -> Arena<BufferSource<'_>, P> {
    Arena::try_new_in(
        BufferSource::new(&mut memory.0[..bytes]),
        request(bytes),
        policy,
    )
    .ok()
    .expect("buffer")
}

struct Trace {
    len: usize,
    moves: usize,
    copied: usize,
    peak: usize,
    after: usize,
}

fn retained<P: TailPolicy>(arena: &Arena<BufferSource<'_>, P>) -> Option<usize> {
    let mut nodes = [None; 1];
    let mut counters = [];
    let mut output = InspectOutput::new(&mut nodes, &mut counters).expect("inspect");
    output.capture(arena);
    output.nodes()[0].expect("arena").stats().retained_bytes()
}

fn growth<P: TailPolicy>(policy: P, bytes: usize, expected: Trace) {
    let mut storage = memory();
    let mut arena = single(&mut storage, bytes, policy);
    let mut v = Vec::<u32, _>::new_in(&arena);
    let mut moves = 0;
    let mut copied = 0;
    let mut peak = 0;
    let mut capacity = 0;
    for i in 0..256_u32 {
        let old = v.as_ptr().addr();
        if let Err(error) = v.try_push(i) {
            assert_eq!(error.error(), ReserveError::Alloc(AllocError::exhausted()));
            assert_eq!(error.into_value(), 128);
            assert_eq!(v.as_ptr().addr(), old);
            break;
        }
        if capacity != v.usable_capacity() {
            assert_eq!(v.usable_capacity(), (capacity * 2).max(4));
            if capacity != 0 && v.as_ptr().addr() != old {
                moves += 1;
                copied += capacity * 4;
            }
            capacity = v.usable_capacity();
            peak = peak.max(arena.used());
            assert_eq!(arena.live_blocks(), 1);
        }
    }
    assert_eq!(v.len(), expected.len);
    assert_eq!(v.usable_capacity(), expected.len);
    assert!(v.iter().copied().eq(0..expected.len as u32));
    assert_eq!(moves, expected.moves);
    assert_eq!(copied, expected.copied);
    assert_eq!(peak, expected.peak);
    drop(v);
    assert_eq!((arena.used(), arena.live_blocks()), (expected.after, 0));
    assert_eq!(retained(&arena), Some(bytes));
    assert_eq!((arena.capacity(), arena.chunk_count()), (bytes, 1));
    assert_eq!(arena.try_trim(1), Ok(TrimReport::new(bytes, 1)));
    assert_eq!((arena.capacity(), arena.chunk_count()), (0, 0));
    assert_eq!(retained(&arena), Some(0));
}

#[test]
fn exact_budget_vec_growth_and_release() {
    growth(
        Bump,
        1024,
        Trace {
            len: 128,
            moves: 5,
            copied: 496,
            peak: 1008,
            after: 1008,
        },
    );
    growth(
        Bump,
        2048,
        Trace {
            len: 256,
            moves: 6,
            copied: 1008,
            peak: 2032,
            after: 2032,
        },
    );
    for bytes in [1024, 2048] {
        growth(
            TailResize,
            bytes,
            Trace {
                len: 256,
                moves: 0,
                copied: 0,
                peak: 1024,
                after: 1024,
            },
        );
        growth(
            TailReclaim,
            bytes,
            Trace {
                len: 256,
                moves: 0,
                copied: 0,
                peak: 1024,
                after: 0,
            },
        );
    }
}

fn forwarded<A: Release>(allocator: A) {
    let mut v = Vec::<u32, _>::new_in(allocator);
    v.try_push(9).expect("first");
    let first = v.as_ptr().addr();
    v.try_reserve_with(15, ReservePolicy::exact())
        .expect("grow");
    assert_eq!(v.usable_capacity(), 16);
    assert_eq!(v.as_ptr().addr(), first);
    assert_eq!(
        v.try_reserve_with(16, ReservePolicy::exact()),
        Err(ReserveError::Alloc(AllocError::exhausted()))
    );
    assert_eq!(&*v, &[9]);
    assert_eq!(v.usable_capacity(), 16);
    v.try_shrink_exact().expect("shrink");
    assert_eq!(v.usable_capacity(), 1);
    v.try_reserve_with(15, ReservePolicy::exact())
        .expect("regrow");
    v.clear();
    assert_eq!(v.usable_capacity(), 16);
    v.try_shrink_exact().expect("logical release");
    assert_eq!(v.usable_capacity(), 0);
}

#[test]
fn forwarding_and_scopes_keep_the_complete_endpoint() {
    let mut storage = memory();
    let mut arena = single(&mut storage, 64, TailReclaim);
    forwarded(&arena);
    forwarded(&mut arena);
    forwarded(Domain::new(&arena).handle());
    forwarded(&arena as &dyn Release);
    assert_eq!(
        arena.try_scope(|frame| forwarded(frame)),
        Ok(ScopeOutcome::Rewound(()))
    );
    assert_eq!((arena.used(), arena.live_blocks()), (0, 0));
}

#[test]
fn an_obstacle_forces_one_move_or_returns_the_uncommitted_input() {
    for bytes in [55, 88] {
        let mut storage = memory();
        let arena = single(&mut storage, bytes, TailReclaim);
        let mut v = Vec::new_in(&arena);
        for i in 0..4_u32 {
            v.try_push(i).expect("initial");
        }
        let old = v.as_ptr().addr();
        let g = arena.try_allocate(request(8).exact()).expect("obstacle");
        // SAFETY: g is an independently owned disjoint block until release.
        unsafe { g.pointer().write(17) };
        let result = v.try_push(4);
        if bytes == 55 {
            assert_eq!(result.expect_err("cannot move").into_value(), 4);
            assert_eq!(v.as_ptr().addr(), old);
            assert_eq!(v.usable_capacity(), 4);
            assert_eq!(&*v, &[0, 1, 2, 3]);
            assert_eq!(arena.used(), 24);
        } else {
            result.expect("move");
            assert_eq!(arena.used(), 56);
            assert_eq!(arena.live_blocks(), 2);
            let moved = v.as_ptr().addr();
            assert_ne!(moved, old);
            for i in 5..16 {
                v.try_push(i).expect("resume tail growth");
            }
            assert_eq!(v.as_ptr().addr(), moved);
            assert_eq!(arena.used(), 88);
            assert!(v.iter().copied().eq(0..16));
        }
        drop(v);
        assert_eq!(arena.used(), 24);
        // SAFETY: g was not among the moved or released values.
        unsafe {
            assert_eq!(g.pointer().read(), 17);
            arena.release(g);
        }
        assert_eq!(arena.used(), if bytes == 55 { 16 } else { 24 });
        assert_eq!(arena.live_blocks(), 0);
    }
}

#[repr(C)]
struct Item<'a> {
    tag: u8,
    drops: &'a Cell<usize>,
}

impl Drop for Item<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

#[test]
fn interleaved_owners_move_padding_and_reference_provenance_only_once() {
    let mut storage = memory();
    let arena = single(&mut storage, 2048, TailReclaim);
    let drops = Cell::new(0);
    let mut a = Vec::new_in(&arena);
    let mut b = Vec::new_in(&arena);
    for i in 0..16 {
        assert!(
            a.try_push(Item {
                tag: i,
                drops: &drops
            })
            .is_ok()
        );
        assert!(
            b.try_push(Item {
                tag: i + 16,
                drops: &drops
            })
            .is_ok()
        );
    }
    assert!(a.iter().map(|i| i.tag).eq(0..16));
    assert!(b.iter().map(|i| i.tag).eq(16..32));
    assert_eq!(drops.get(), 0);
    drop(a);
    drop(b);
    assert_eq!(drops.get(), 32);
    assert_eq!(arena.live_blocks(), 0);
}

fn parent_release<P: TailPolicy>(policy: P, leak: bool) {
    let mut storage = memory();
    let mut arena = single(&mut storage, 128, policy);
    let outcome = arena.try_scope(|parent| {
        let mut a = parent.try_allocate(request(32).exact()).expect("parent");
        let parent_address = a.pointer().addr().get();
        let child = parent.try_scope(|child| {
            // SAFETY: Parent still owns the block. No values are preserved
            // and an inactive frame cannot resize, even to the same size.
            unsafe {
                assert_eq!(
                    parent.try_resize(&mut a, request(32).exact(), &[]),
                    Err(AllocError::would_block())
                );
                parent.release(a);
            }
            let mut vec = Vec::new_in(child);
            vec.try_push(1_u32).expect("child");
            assert_eq!(vec.as_ptr().addr(), parent_address + 32);
            if leak {
                forget(vec);
            }
            13
        });
        assert_eq!(
            child,
            Ok(if leak {
                ScopeOutcome::OutstandingAllocations(13)
            } else {
                ScopeOutcome::Rewound(13)
            })
        );
        let next = parent.try_scope(|sibling| {
            let block = sibling.try_allocate(request(4).exact()).expect("sibling");
            assert_eq!(
                block.pointer().addr().get(),
                parent_address + if leak { 48 } else { 32 }
            );
            // SAFETY: This sibling alone owns the new block.
            unsafe { sibling.release(block) };
        });
        assert_eq!(next, Ok(ScopeOutcome::Rewound(())));
    });
    if leak {
        assert_eq!(outcome, Ok(ScopeOutcome::OutstandingAllocations(())));
        assert_eq!((arena.used(), arena.live_blocks()), (48, 1));
        assert_eq!(arena.blocked_scopes(), 2);
        assert_eq!(
            arena.try_reset(),
            Err(ArenaResetError::OutstandingAllocations)
        );
        assert_eq!(arena.try_trim(1), Ok(TrimReport::default()));
        let SourceOutcome::Busy(arena) = arena.try_into_source() else {
            panic!("a forgotten owner must keep its lease");
        };
        assert_eq!((arena.chunk_count(), arena.live_blocks()), (1, 1));
    } else {
        assert_eq!(outcome, Ok(ScopeOutcome::Rewound(())));
        assert_eq!((arena.used(), arena.live_blocks()), (0, 0));
        assert_eq!(arena.blocked_scopes(), 0);
    }
}

#[test]
fn a_parent_release_before_child_allocation_never_pays_for_a_child_leak() {
    for leak in [false, true] {
        parent_release(Bump, leak);
        parent_release(TailResize, leak);
        parent_release(TailReclaim, leak);
    }
}

#[test]
fn a_grandchild_leak_only_blocks_its_own_ancestors() {
    let mut storage = memory();
    let mut arena = single(&mut storage, 64, TailReclaim);
    let outcome = arena.try_scope(|outer| {
        let child = outer.try_scope(|middle| {
            let leaked = middle.try_scope(|inner| {
                let _outstanding = inner.try_allocate(request(16).exact()).expect("raw owner");
            });
            assert_eq!(leaked, Ok(ScopeOutcome::OutstandingAllocations(())));
        });
        assert_eq!(child, Ok(ScopeOutcome::OutstandingAllocations(())));
        let suffix = outer
            .try_allocate(request(48).exact())
            .expect("safe suffix");
        // SAFETY: Only the outer frame's own suffix is released. This
        // cannot invalidate the forgotten block from the inner frame.
        unsafe { outer.release(suffix) };
    });
    assert_eq!(outcome, Ok(ScopeOutcome::OutstandingAllocations(())));
    assert_eq!((arena.used(), arena.live_blocks()), (16, 1));
    assert_eq!(arena.blocked_scopes(), 3);
    let sibling = try_with_vec(&mut arena, |v| v.try_push(1_u32).is_ok());
    assert_eq!(sibling, Ok(ScopeOutcome::Rewound(true)));
    assert_eq!((arena.used(), arena.live_blocks()), (16, 1));
    assert_eq!(arena.blocked_scopes(), 3);
}

#[test]
fn no_old_tail_survives_even_an_empty_frame_or_an_unwinding_child() {
    let mut storage = memory();
    let mut arena = single(&mut storage, 128, TailReclaim);
    let a = arena.try_allocate(request(32).exact()).expect("root");
    assert_eq!(arena.try_scope(|_| {}), Ok(ScopeOutcome::Rewound(())));
    // SAFETY: a still belongs to the root, though no longer a candidate.
    unsafe { arena.release(a) };
    assert_eq!(arena.used(), 32);
    let outcome = arena.try_scope(|parent| {
        let b = parent.try_allocate(request(16).exact()).expect("parent");
        let panic = catch_unwind(AssertUnwindSafe(|| {
            let _ = parent.try_scope(|_| panic!("empty unwind"));
        }));
        assert!(panic.is_err());
        let old = b.pointer().addr().get();
        // SAFETY: parent can return b but must not rewind it.
        unsafe { parent.release(b) };
        let panic = catch_unwind(AssertUnwindSafe(|| {
            let _ = parent.try_scope(|child| {
                let _ = child.try_allocate(request(8).exact()).expect("raw");
                panic!("leak");
            });
        }));
        assert!(panic.is_err());
        let p = parent
            .try_allocate(request(8).exact())
            .expect("blocked ancestor can still allocate");
        assert_eq!(p.pointer().addr().get(), old + 24);
        // SAFETY: p was allocated by the resumed parent.
        unsafe { parent.release(p) };
    });
    assert_eq!(outcome, Ok(ScopeOutcome::OutstandingAllocations(())));
    assert_eq!((arena.used(), arena.blocked_scopes()), (56, 2));
}

fn abandon<T>(value: T) {
    forget(value);
}

#[test]
fn typed_view_keeps_its_backing_even_when_the_borrow_is_forgotten() {
    let mut storage = memory();
    let mut arena = single(&mut storage, 64, TailReclaim);
    let outcome = try_with_vec(&mut arena, |v| {
        assert!(v.is_empty());
        v.try_reserve(16).expect("full");
        assert_eq!(v.capacity(), 16);
        for i in 0..16_u32 {
            v.try_push(i).expect("reserved");
        }
        assert_eq!(v.try_push(16).expect_err("full").into_value(), 16);
        v.as_mut_slice()[1] = 42;
        assert_eq!(v.as_slice()[1], 42);
        assert_eq!(v.len(), 16);
        v.clear();
        assert_eq!(v.capacity(), 16);
        abandon(v);
        Err::<(), _>("business error")
    });
    assert_eq!(outcome, Ok(ScopeOutcome::Rewound(Err("business error"))));
    assert_eq!((arena.used(), arena.live_blocks()), (0, 0));
    drop(arena);
    let mut arena = single(&mut storage, 4 * size_of::<Item<'_>>(), TailReclaim);
    let drops = Cell::new(0);
    let outcome = try_with_vec(&mut arena, |v| {
        for tag in 0..4 {
            assert!(v.try_push(Item { tag, drops: &drops }).is_ok());
        }
        let rejected = v
            .try_push(Item {
                tag: 7,
                drops: &drops,
            })
            .expect_err("full")
            .into_value();
        drop(rejected);
        v.pop()
    });
    let Ok(ScopeOutcome::Rewound(Some(taken))) = outcome else {
        panic!("ownership")
    };
    assert_eq!(taken.tag, 3);
    assert_eq!(drops.get(), 4);
    drop(taken);
    assert_eq!(drops.get(), 5);
    let outcome = try_with_vec(&mut arena, |v| {
        v.try_push(()).expect("zst");
        v.capacity()
    });
    assert_eq!(outcome, Ok(ScopeOutcome::Rewound(usize::MAX)));
    assert_eq!(
        arena.try_scope(|frame| {
            forget(Vec::<u32, _>::new_in(frame));
            let mut z = Vec::new_in(frame);
            z.try_push(()).expect("zst");
            forget(z);
        }),
        Ok(ScopeOutcome::Rewound(()))
    );
    assert_eq!(arena.blocked_scopes(), 0);
}

struct PanicOnDrop<'a>(&'a Cell<usize>);

impl Drop for PanicOnDrop<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
        panic!("element destructor");
    }
}

#[test]
fn typed_owner_is_dropped_before_the_guard_on_unwind() {
    let mut storage = memory();
    let mut arena = single(&mut storage, 128, TailReclaim);
    let drops = Cell::new(0);
    let panic = catch_unwind(AssertUnwindSafe(|| {
        let _ = try_with_vec(&mut arena, |v| {
            assert!(
                v.try_push(Item {
                    tag: 1,
                    drops: &drops
                })
                .is_ok()
            );
            panic!("callback");
        });
    }));
    assert!(panic.is_err());
    assert_eq!(drops.get(), 1);
    let panic = catch_unwind(AssertUnwindSafe(|| {
        let _ = try_with_vec(&mut arena, |v| {
            assert!(v.try_push(PanicOnDrop(&drops)).is_ok());
            assert!(v.try_push(PanicOnDrop(&drops)).is_ok());
        });
    }));
    assert!(panic.is_err());
    assert_eq!(drops.get(), 2);
    assert_eq!((arena.used(), arena.live_blocks()), (0, 0));
    assert_eq!(arena.blocked_scopes(), 0);
}

struct ReleaseOther<'a> {
    allocator: &'a dyn Release,
    other: Option<LiveBlock>,
}

impl Drop for ReleaseOther<'_> {
    fn drop(&mut self) {
        // SAFETY: This element uniquely owns the independent old block.
        unsafe { self.allocator.release(self.other.take().expect("owned")) };
    }
}

#[test]
fn a_destructor_can_release_a_different_block_in_its_own_frame() {
    let mut storage = memory();
    let mut arena = single(&mut storage, 256, TailReclaim);
    assert_eq!(
        arena.try_scope(|frame| {
            let mut v = Vec::new_in(frame);
            let other = frame.try_allocate(request(8).exact()).expect("other");
            let previous = other.pointer().addr().get();
            assert!(
                v.try_push(ReleaseOther {
                    allocator: frame,
                    other: Some(other)
                })
                .is_ok()
            );
            drop(v);
            let next = frame
                .try_allocate(request(4).exact())
                .expect("only top reverted");
            assert_eq!(next.pointer().addr().get(), previous + 8);
            // SAFETY: next is the only live block in this frame.
            unsafe { frame.release(next) };
        }),
        Ok(ScopeOutcome::Rewound(()))
    );
}

#[cfg(all(feature = "quota", feature = "stats"))]
#[test]
fn outer_quota_and_stats_see_one_net_growth_or_failure() {
    let mut storage = memory();
    let arena = single(&mut storage, 128, TailReclaim);
    let stats = Stats::new(Quota::new(&arena, QuotaLimits::new(32, 1)));
    let mut v = Vec::new_in(&stats);
    for i in 0..8_u32 {
        v.try_push(i).expect("one block");
    }
    assert_eq!(v.try_push(8).expect_err("over budget").into_value(), 8);
    assert_eq!(&*v, &[0, 1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(stats.inner().stats().live_requested_bytes(), 32);
    assert_eq!(stats.inner().stats().live_blocks(), 1);
    assert_eq!(arena.used(), 32);
    let mut nodes = [None; 3];
    let mut counters = [None; 1];
    let mut output = InspectOutput::new(&mut nodes, &mut counters).expect("inspect");
    output.capture(&stats);
    let summary = output.nodes()[0].expect("stats").stats();
    assert_eq!(summary.live_requested_bytes(), Some(32));
    assert_eq!(summary.peak_live_bytes(), Some(32));
    let failures = output.counters()[0].expect("resize");
    assert_eq!(failures.name(), "allocx-stats::resize_failures");
    assert_eq!(failures.value(), 1);
    drop(v);
    assert_eq!(stats.inner().stats().live_requested_bytes(), 0);
    assert_eq!(arena.used(), 0);
}

#[cfg(all(feature = "string", feature = "deque"))]
#[test]
fn string_growth_preserves_utf8_but_wrapped_deque_needs_a_disjoint_replacement() {
    let mut storage = memory();
    let arena = single(&mut storage, 128, TailReclaim);
    let mut text = String::try_from_str_in("松", &arena).expect("initial");
    let first = text.as_str().as_ptr().addr();
    text.try_push_str("树🌲").expect("grow");
    assert_eq!(text.as_str(), "松树🌲");
    assert_eq!(text.as_str().as_ptr().addr(), first);
    drop(text);
    assert_eq!(arena.used(), 0);
    let mut deque = VecDeque::try_with_capacity_in(4, &arena).expect("deque");
    for i in 0..4_u32 {
        deque.try_push_back(i).expect("initial");
    }
    assert_eq!(deque.pop_front(), Some(0));
    deque.try_push_back(4).expect("wrap");
    deque.try_push_back(5).expect("linearize");
    assert!(deque.iter().copied().eq(1..=5));
    assert_eq!(arena.used(), 16 + deque.requested_bytes());
    drop(deque);
    assert_eq!(arena.used(), 16);
}

#[cfg(feature = "panic-api")]
#[test]
fn scratch_panic_api_releases_the_live_prefix_before_rewind() {
    let mut storage = memory();
    let mut arena = single(&mut storage, 4 * size_of::<Item<'_>>(), TailReclaim);
    let drops = Cell::new(0);
    let failure = catch_unwind(AssertUnwindSafe(|| {
        let _ = try_with_vec(&mut arena, |v| {
            v.reserve(4);
            for tag in 0..5 {
                v.push(Item { tag, drops: &drops });
            }
        });
    }));
    assert!(failure.is_err());
    assert_eq!(drops.get(), 5);
    assert_eq!(arena.used(), 0);
    assert_eq!(arena.live_blocks(), 0);
    assert_eq!(arena.blocked_scopes(), 0);
}
