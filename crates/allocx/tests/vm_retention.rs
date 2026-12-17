//! Distinguish engine returns from VM receipts. Real OS tests never dereference
//! a returned allocation or a page whose state is uncertain.
#![cfg(all(
    feature = "vm",
    feature = "buddy",
    feature = "arena",
    not(miri),
    any(
        all(
            any(target_os = "linux", target_os = "android"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]

use core::{alloc::Layout, mem::MaybeUninit};
use std::{collections::BTreeSet, vec};

use allocx::{
    arena::{Arena, Bump},
    buddy::{Borrowed, Buddy, BuddyOptions, Geometry, Index16, Index32, Links, Native},
    core::{AllocRequest, Allocate, Release, Trim},
    source::{ExtentSource, SourceOutcome},
    vm::{PageState, PurgeLimits, PurgePolicy, VmMode, VmOptions, VmPlan, VmSource},
};

const MIB: usize = 1024 * 1024;
const LIMITS: PurgeLimits = PurgeLimits {
    max_pages: usize::MAX,
    max_checks: usize::MAX,
    max_calls: usize::MAX,
};

#[derive(Clone, Copy, Debug)]
enum Pins {
    One,
    Striped,
    Random,
    None,
}

fn request(size: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(size, 1).expect("layout")).expect("request")
}

fn bytes(buf: &mut [MaybeUninit<u8>], layout: Layout) -> &mut [MaybeUninit<u8>] {
    let offset = buf.as_ptr().align_offset(layout.align());
    &mut buf[offset..offset + layout.size()]
}

fn compare<C: Links>(capacity: usize, order: u32, pins: Pins) {
    let root = 1usize << order;
    let roots = capacity / root;
    let geometry = Geometry::try_new(
        BuddyOptions {
            min_order: 4,
            root_order: order,
        },
        roots,
    )
    .expect("geometry");
    let table = geometry.metadata_plan::<C>().expect("directory");
    let mut directory = vec![MaybeUninit::uninit(); table.layout.size() + table.layout.align()];
    let vm = VmPlan::try_new(1, VmMode::Flat, VmOptions::default()).expect("page size");
    let p = vm.page_size();
    assert!(p <= root);
    let slack = root - p;
    let policy = VmOptions::default().with_purge(PurgePolicy::Watermarks { low: 0, high: 1 });
    let plan = if root == p {
        VmPlan::try_new(capacity, VmMode::Runs, policy)
    } else {
        VmPlan::try_aligned(capacity + slack, policy, &[root])
    }
    .expect("layout");
    let layout = plan.metadata_layout();
    let mut pages = vec![MaybeUninit::uninit(); layout.size() + layout.align()];
    let source = VmSource::try_indexed_in(plan, bytes(&mut pages, layout)).expect("runs");
    let storage = Borrowed::<C>::new(bytes(&mut directory, table.layout));
    let mut buddy = Buddy::try_new_in(source, geometry, storage).expect("buddy");
    let req = request(4096);
    let mut blocks = Vec::new();
    for i in 0..capacity / 4096 {
        let ptr = buddy.try_allocate(req.exact()).expect("fill roots");
        // SAFETY: This is a live block in this domain.
        unsafe { ptr.pointer().write(i as u8) };
        blocks.push((ptr, i));
    }
    assert_eq!(buddy.root_count(), roots);
    assert!(buddy.try_allocate(req.exact()).is_err());
    let mut seen = BTreeSet::new();
    let mut alive = Vec::new();
    let mut seed = 0x98ae5b31u64;
    for (ptr, i) in blocks {
        let base = ptr.pointer().addr().get() & !(root - 1);
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let pin = match pins {
            Pins::One => i == 0,
            Pins::Striped => !seen.contains(&base),
            Pins::Random => (seed >> 56) < 3,
            Pins::None => false,
        };
        if pin {
            alive.push((ptr, i));
            seen.insert(base);
        } else {
            // SAFETY: One unique block, original request, original allocator.
            unsafe { buddy.release(ptr) };
        }
    }
    assert_eq!(
        buddy
            .try_reclaim_free(usize::MAX)
            .expect("no trim yet")
            .bytes_decommitted(),
        0
    );
    let returned = buddy.try_trim(usize::MAX).expect("empty roots");
    let expected = capacity - seen.len() * root;
    assert_eq!(returned.bytes_released(), expected);
    let discarded = buddy.try_purge_step(LIMITS).expect("purge").completed_pages * p;
    assert_eq!(discarded, expected);
    assert_eq!(
        buddy
            .try_reclaim_free(usize::MAX)
            .expect("nothing else")
            .committed_bytes_remaining(),
        Some(capacity - expected)
    );
    println!(
        "root={root} count={roots} pins={pins:?} survivors={} slack={slack} buddy_metadata={} vm_metadata={} trim={} discard={discarded}",
        alive.len(),
        table.layout.size(),
        layout.size(),
        returned.bytes_released()
    );
    for (ptr, i) in alive {
        // SAFETY: Its entire root stayed live, including all intrinsic list links.
        unsafe {
            assert_eq!(ptr.pointer().read(), i as u8);
            buddy.release(ptr);
        }
    }
    buddy.try_trim(usize::MAX).expect("finish");
    buddy.try_reclaim_free(usize::MAX).expect("finish discard");
    let again = buddy.try_allocate(req.exact()).expect("regrowth");
    // SAFETY: New block after full trim, with the same request.
    unsafe {
        again.pointer().write(7);
        buddy.release(again)
    }
    assert!(buddy.try_allocate(request(root + 1).exact()).is_err());
    let SourceOutcome::Released((mut source, _)) = buddy.try_into_parts() else {
        panic!("live")
    };
    source.try_close().expect("close");
}

#[test]
fn small_roots_recover_only_unpinned_storage() {
    for order in [24, 20, 16] {
        for pins in [Pins::One, Pins::Striped, Pins::Random, Pins::None] {
            compare::<Native>(16 * MIB, order, pins);
        }
    }
    compare::<Index32>(16 * MIB, 20, Pins::Random);
    compare::<Index16>(256 * 1024, 16, Pins::Striped);
}

#[test]
fn over_root_requests_use_an_independent_owner_and_original_request() {
    let mut table = vec![PageState::ReservedFree; 8192];
    let mut large = VmSource::try_new(32 * MIB, &mut table).expect("large owner");
    let req =
        AllocRequest::try_new(Layout::from_size_align(16 * MIB + 1, 2 * MIB).expect("layout"))
            .expect("large");
    let e = large.try_acquire(req).expect("one contiguous lease");
    assert!(e.len() >= req.layout().size());
    assert!(e.base().addr().get().is_multiple_of(req.layout().align()));
    assert_eq!(
        large
            .try_decommit_free(usize::MAX)
            .expect("live")
            .bytes_decommitted(),
        0
    );
    let last = req.layout().size() - 1;
    // SAFETY: Last requested byte is in this one original live extent.
    unsafe {
        e.base().add(last).write(0xa1);
        assert_eq!(e.base().add(last).read(), 0xa1);
        large.release_extent(e);
    }
    assert!(
        large
            .try_decommit_free(usize::MAX)
            .expect("large discard")
            .bytes_decommitted()
            > 16 * MIB
    );
    large.try_close().expect("close");
}

#[test]
fn arena_forwards_bounded_maintenance_but_not_trim() {
    let mut data = [PageState::ReservedFree; 64];
    let source = VmSource::try_new(64 * 4096, &mut data).expect("arena VM");
    let p = source.page_size();
    let mut arena = Arena::<_, Bump, 4>::try_chunked_in(source, p.trailing_zeros(), Bump)
        .ok()
        .expect("arena");
    let r = request(p);
    let a = arena.try_allocate(r.exact()).expect("first");
    let b = arena.try_allocate(r.exact()).expect("second");
    // SAFETY: Original allocations; b can be returned independently of a.
    unsafe {
        a.pointer().write(13);
        arena.release(b)
    };
    assert_eq!(arena.try_purge_step(LIMITS).expect("no trim").calls, 0);
    assert_eq!(arena.try_trim(1).expect("trim").bytes_released(), p);
    assert_eq!(
        arena.try_purge_step(LIMITS).expect("purge").completed_pages,
        1
    );
    // SAFETY: The first chunk is still exclusively leased by the arena.
    unsafe {
        assert_eq!(a.pointer().read(), 13);
        arena.release(a)
    }
}
