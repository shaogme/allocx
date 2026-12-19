//! Checks this workspace's consumers; omitted from the independent hasher package.
use allocx_bench::HostSystem;
use allocx_hash::{HashMap, HashSet};
use allocx_hasher::{FoldBuild, Sip13Build, Sip24Build, Xxh3Bytes};
use allocx_indexmap::IndexMap;
use core::{
    hash::BuildHasher,
    mem::{align_of, size_of},
};
use foldhash::fast::FixedState;

fn tables<B: BuildHasher + Clone>(b: B) {
    let mut map: HashMap<u64, u64, _, _> = HashMap::with_hasher_in(b.clone(), HostSystem);
    let mut set: HashSet<u64, _, _> = HashSet::with_hasher_in(b.clone(), HostSystem);
    let mut order: IndexMap<u64, u64, _, _> = IndexMap::with_hasher_in(b, HostSystem);
    for k in 0..128 {
        assert!(map.try_insert(k, 3 * k).is_ok());
        assert!(set.try_insert(k).is_ok());
        assert!(order.try_insert(k, 3 * k).is_ok());
    }
    for k in 0..128 {
        assert_eq!(map.get(&k), Some(&(3 * k)));
        assert!(set.contains(&k));
        assert_eq!(order.get(&k), Some(&(3 * k)));
    }
}

#[test]
fn builders_work_on_unmodified_map_set_and_indexmap() {
    tables(FoldBuild::with_seed(5));
    tables(Sip13Build::with_key([23; 16]));
    tables(Sip24Build::with_key([42; 16]));
}

#[test]
fn fold_wrapper_does_not_enlarge_existing_swiss_table() {
    type New = HashMap<u64, u64, HostSystem, FoldBuild>;
    type Old = HashMap<u64, u64, HostSystem, FixedState>;
    assert_eq!(size_of::<New>(), size_of::<Old>());
    assert_eq!(align_of::<New>(), align_of::<Old>());
    assert_eq!(size_of::<FoldBuild>(), size_of::<FixedState>());
    println!(
        "bytes: map={} align={} builder={} keyed13={} stream13={} xxh={}",
        size_of::<New>(),
        align_of::<New>(),
        size_of::<FoldBuild>(),
        size_of::<Sip13Build>(),
        size_of::<<Sip13Build as BuildHasher>::Hasher>(),
        size_of::<Xxh3Bytes>()
    );
}
