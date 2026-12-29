#![cfg(all(
    feature = "box",
    feature = "rc",
    feature = "arc",
    target_has_atomic = "ptr"
))]

use allocx::{
    arc::Arc,
    boxed::Box,
    core::{
        AllocError, AllocGoal, Allocate, BuildError, LiveBlock, Release, ReserveError, TryDefault,
        TryDefaultIn,
    },
    rc::Rc,
};
use allocx_bench::HostSystem;
use allocx_testkit::FaultInjectingAllocator;
use core::{cell::Cell, num::NonZeroUsize, ptr};
use std::panic::{AssertUnwindSafe, catch_unwind};

#[cfg(all(feature = "vec", feature = "indextree", feature = "indexmap"))]
use allocx::{indexmap::IndexMap, indextree::Forest, vec::Vec};

thread_local! {
    static VALUES: Cell<usize> = const { Cell::new(0) };
    static DROPS: Cell<usize> = const { Cell::new(0) };
    static REQUESTS: Cell<usize> = const { Cell::new(0) };
    static DOMAINS: Cell<usize> = const { Cell::new(0) };
}

struct Payload(usize);

impl Default for Payload {
    fn default() -> Self {
        let serial = VALUES.get() + 1;
        VALUES.set(serial);
        Self(serial)
    }
}

impl Drop for Payload {
    fn drop(&mut self) {
        DROPS.set(DROPS.get() + 1);
    }
}

struct Selected(usize);

impl Default for Selected {
    fn default() -> Self {
        let serial = DOMAINS.get() + 1;
        DOMAINS.set(serial);
        Self(serial)
    }
}

// SAFETY: This endpoint issues no blocks.
unsafe impl Allocate for Selected {
    fn try_allocate(&self, _: AllocGoal) -> Result<LiveBlock, AllocError> {
        REQUESTS.set(REQUESTS.get() + 1);
        Err(AllocError::quota_exceeded())
    }
}

// SAFETY: There are no valid release calls for an endpoint that never issues.
unsafe impl Release for Selected {
    unsafe fn release(&self, _: LiveBlock) {
        panic!("this domain never issued a block")
    }
}

fn refuse_default<C>()
where
    C: TryDefault<DefaultAllocator = Selected, Error = BuildError<Payload, Selected>>,
{
    let values = VALUES.get();
    let domains = DOMAINS.get();
    let drops = DROPS.get();
    let requests = REQUESTS.get();
    let err = C::try_default().err().expect("selected domain refused");
    let parts = err.into_parts();
    assert_eq!(
        parts.error,
        ReserveError::Alloc(AllocError::quota_exceeded())
    );
    assert_eq!(parts.value.0, values + 1);
    assert_eq!(parts.allocator.0, domains + 1);
    assert_eq!(VALUES.get(), values + 1);
    assert_eq!(DOMAINS.get(), domains + 1);
    assert_eq!(REQUESTS.get(), requests + 1);
    assert_eq!(DROPS.get(), drops);
    drop(parts);
    assert_eq!(DROPS.get(), drops + 1);
}

#[test]
fn defaults_recover_the_only_payload_and_selected_allocator_without_clone() {
    refuse_default::<Box<Payload, Selected>>();
    refuse_default::<Rc<Payload, Selected>>();
    refuse_default::<Arc<Payload, Selected>>();
}

#[test]
fn zst_box_uses_no_block_while_shared_owners_still_need_a_control_block() {
    let boxed = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let rc = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let arc = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let value = Box::<(), _>::try_default_in(&boxed).unwrap_or_else(|_| panic!("no block"));
    assert!(ptr::eq(*value.allocator(), &boxed));
    assert_eq!(boxed.requests_seen(), 0);
    let rc_parts = Rc::<(), _>::try_default_in(&rc)
        .err()
        .expect("control block")
        .into_parts();
    let arc_parts = Arc::<(), _>::try_default_in(&arc)
        .err()
        .expect("control block")
        .into_parts();
    assert!(ptr::eq(rc_parts.allocator, &rc));
    assert!(ptr::eq(arc_parts.allocator, &arc));
    assert_eq!((rc.requests_seen(), arc.requests_seen()), (1, 1));
}

struct Panicking;

impl Default for Panicking {
    fn default() -> Self {
        panic!("payload default failed")
    }
}

#[test]
fn default_payload_unwind_is_not_an_allocation_error() {
    let domain = FaultInjectingAllocator::new(HostSystem, None);
    assert!(
        catch_unwind(AssertUnwindSafe(|| Box::<Panicking, _>::try_default_in(
            &domain
        )))
        .is_err()
    );
    assert!(
        catch_unwind(AssertUnwindSafe(|| Rc::<Panicking, _>::try_default_in(
            &domain
        )))
        .is_err()
    );
    assert!(
        catch_unwind(AssertUnwindSafe(|| Arc::<Panicking, _>::try_default_in(
            &domain
        )))
        .is_err()
    );
    assert_eq!(domain.requests_seen(), 0);
}

#[cfg(all(feature = "vec", feature = "indextree", feature = "indexmap"))]
thread_local! {
    static BUILDERS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(all(feature = "vec", feature = "indextree", feature = "indexmap"))]
struct Builder(usize);

#[cfg(all(feature = "vec", feature = "indextree", feature = "indexmap"))]
impl Default for Builder {
    fn default() -> Self {
        let serial = BUILDERS.get() + 1;
        BUILDERS.set(serial);
        Self(serial)
    }
}

#[cfg(all(feature = "vec", feature = "indextree", feature = "indexmap"))]
#[test]
fn empty_owners_use_their_selected_domains_without_requesting_storage() {
    let domains = DOMAINS.get();
    let requests = REQUESTS.get();
    let builders = BUILDERS.get();
    let vec = Vec::<Payload, Selected>::try_default().expect("empty vec");
    let forest = Forest::<Payload, Selected>::try_default().expect("empty forest");
    let map = IndexMap::<Payload, Payload, Selected, Builder>::try_default().expect("empty map");
    assert!(vec.is_empty() && forest.is_empty() && map.is_empty());
    assert_eq!(vec.allocator().0, domains + 1);
    assert_eq!(forest.allocator().0, domains + 2);
    assert_eq!(map.allocator().0, domains + 3);
    assert_eq!(map.hasher().0, builders + 1);
    assert_eq!(BUILDERS.get(), builders + 1);
    assert_eq!(DOMAINS.get(), domains + 3);
    assert_eq!(REQUESTS.get(), requests);
}
