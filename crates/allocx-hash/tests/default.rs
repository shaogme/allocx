use allocx_bench::HostSystem;
use allocx_core::{NewIn, TryDefaultIn};
use allocx_hash::{HashMap, HashSet};
use allocx_testkit::FaultInjectingAllocator;
use core::{cell::Cell, hash::BuildHasher, num::NonZeroUsize, ptr};
use std::hash::DefaultHasher;

thread_local! {
    static BUILDS: Cell<usize> = const { Cell::new(0) };
}

struct Chosen(usize);

impl Default for Chosen {
    fn default() -> Self {
        let number = BUILDS.get() + 1;
        BUILDS.set(number);
        Self(number)
    }
}

impl BuildHasher for Chosen {
    type Hasher = DefaultHasher;

    fn build_hasher(&self) -> Self::Hasher {
        panic!("an empty construction must not hash")
    }
}

struct NeitherHashNorEq;

#[test]
fn default_builder_is_selected_once_per_empty_table_without_allocating() {
    BUILDS.set(0);
    let domain = FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(1));
    let map = HashMap::<NeitherHashNorEq, NeitherHashNorEq, _, Chosen>::try_default_in(&domain)
        .expect("NewIn is infallible");
    let set = HashSet::<NeitherHashNorEq, _, Chosen>::new_in(&domain);
    assert!(map.is_empty() && set.is_empty());
    assert_eq!((map.hasher().0, set.hasher().0), (1, 2));
    assert_eq!(BUILDS.get(), 2);
    assert!(ptr::eq(*map.allocator(), &domain));
    assert!(ptr::eq(*set.allocator(), &domain));
    assert_eq!(domain.requests_seen(), 0);
}
