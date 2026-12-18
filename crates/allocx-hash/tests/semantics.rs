use std::{
    alloc::Layout,
    array,
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    hash::{BuildHasher, BuildHasherDefault, DefaultHasher, Hash, Hasher},
    iter::once,
    mem::{MaybeUninit, swap},
    num::NonZeroUsize,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
};

use allocx_arena::{Arena, Bump};
use allocx_buffer::BufferSource;
use allocx_core::{
    AllocRequest, Release, TryClone, TryCloneIn, TryExtend, TryFromBorrowedIn, TryFromIterIn,
    TryReserve,
};
use allocx_hash::{
    Backend, DuplicateHit, Entry, HashMap, HashSet, InsertOutcome, SetInsertOutcome, Swiss,
};
use allocx_string::String as Owned;
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};
use allocx_vec::Vec as Array;

#[cfg(feature = "tpht-chained")]
use allocx_hash::TphtChained;

type Builder = BuildHasherDefault<DefaultHasher>;

#[derive(Clone, Default)]
struct Constant;

#[derive(Debug)]
#[repr(align(128))]
struct Marker;

#[derive(Debug, Eq)]
struct Broken(u8);

impl Hash for Broken {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u8(0);
    }
}

impl PartialEq for Broken {
    fn eq(&self, other: &Self) -> bool {
        assert_ne!(other.0, u8::MAX, "injected Eq panic");
        self.0 == 0 || self.0 == other.0
    }
}

impl Hasher for Constant {
    fn finish(&self) -> u64 {
        3
    }

    fn write(&mut self, _: &[u8]) {}
}

fn allocator() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: if cfg!(miri) { 65536 } else { 1 << 20 },
        max_alignment: 4096,
        max_metadata_records: 24,
    })
    .expect("model")
}

fn compare<B: Backend<u64>>() {
    let a = allocator();
    let mut m = HashMap::<u64, u64, _, _, B>::with_hasher_in(Builder::default(), &a);
    let mut s = HashSet::<u64, _, _, B>::with_hasher_in(Builder::default(), &a);
    let mut reference = BTreeMap::new();
    let mut x = 123u64;
    for i in 0..if cfg!(miri) { 65 } else { 20_000 } {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
        let k = (x >> 32) % 911;
        match x % 8 {
            0..=3 => {
                let old = reference.insert(k, i);
                assert_eq!(
                    m.try_insert(k, i).expect("put"),
                    old.map_or(InsertOutcome::Inserted, |v| InsertOutcome::Replaced {
                        unused_key: k,
                        old_value: v
                    })
                );
                assert_eq!(
                    s.try_insert(k).expect("add"),
                    if old.is_some() {
                        SetInsertOutcome::AlreadyPresent(k)
                    } else {
                        SetInsertOutcome::Inserted
                    }
                );
            }
            4 | 5 => {
                let old = reference.remove(&k);
                assert_eq!(m.remove_entry(&k), old.map(|v| (k, v)));
                assert_eq!(s.take(&k), old.map(|_| k));
            }
            6 => {
                if let Some(v) = m.get_mut(&k) {
                    *v ^= i;
                }
                if let Some(v) = reference.get_mut(&k) {
                    *v ^= i;
                }
            }
            _ => {
                assert_eq!(m.get(&k), reference.get(&k));
                assert_eq!(s.get(&k), reference.get_key_value(&k).map(|(k, _)| k));
            }
        }
        assert_eq!(m.len(), reference.len());
        assert_eq!(s.len(), reference.len());
        assert!(m.len() <= m.capacity() && s.len() <= s.capacity());
        if i % 511 == 510 {
            m.try_shrink_to_fit().expect("shrink");
            s.try_shrink_to_fit().expect("shrink");
            m.try_reserve(257).expect("reserve");
            for (k, v) in &reference {
                assert_eq!(m.get(k), Some(v));
                assert!(s.contains(k));
            }
        }
    }
    let dst = allocator();
    let handle: &dyn Release = &dst;
    let copy = TryCloneIn::try_clone_in(&m, handle).expect("rebind map");
    let keys = TryCloneIn::try_clone_in(&s, handle).expect("rebind set");
    assert_eq!(m, copy);
    assert_eq!(s, keys);
    assert_eq!(TryClone::try_clone(&m).expect("copy"), copy);
    assert_eq!(TryClone::try_clone(&s).expect("copy"), keys);
    assert_eq!(m.into_iter().collect::<BTreeMap<_, _>>(), reference);
    assert_eq!(
        s.into_iter().collect::<BTreeSet<_>>(),
        reference.into_keys().collect()
    );
    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
}

fn collision<B: Backend<u64>>() {
    let a = allocator();
    let count = if cfg!(miri) { 20 } else { 991 };
    let gate = FaultInjectingAllocator::new(&a, NonZeroUsize::new(2));
    let mut m = HashMap::<u64, u64, _, _, B>::with_hasher_in(
        BuildHasherDefault::<Constant>::default(),
        &gate,
    );
    TryReserve::try_reserve(&mut m, count).expect("reserve");
    let first = m.capacity();
    for i in 0..first as u64 {
        m.try_insert(i, i + 1).expect("consecutive insert");
    }
    assert_eq!(gate.requests_seen(), 1);
    for i in 0..first as u64 {
        assert_eq!(m.get(&i), Some(&(i + 1)));
    }
    assert_eq!(
        m.try_insert(3, 8).expect("replace"),
        InsertOutcome::Replaced {
            unused_key: 3,
            old_value: 4
        }
    );
    assert_eq!(gate.requests_seen(), 1);
    let mut visited = BTreeSet::new();
    let removed: Vec<_> = m
        .extract_if(|&k, v| {
            assert!(visited.insert(k));
            *v = k + 7;
            k % 3 == 0
        })
        .collect();
    assert_eq!(removed.len(), first.div_ceil(3));
    assert_eq!(visited.len(), first);
    for i in 0..first as u64 {
        assert_eq!(m.get(&i).copied(), (i % 3 != 0).then_some(i + 7));
    }
    assert_eq!(gate.requests_seen(), 1);
    let mut retained = 0;
    m.retain(|_, _| {
        retained += 1;
        false
    });
    assert_eq!(retained, first - removed.len());
    assert!(m.is_empty());
    m.clear();
    assert_eq!(m.capacity(), first);
}

fn entries<B: Backend<u64>>() {
    let a = allocator();
    let mut m = HashMap::<u64, u64, _, _, B>::with_hasher_in(Builder::default(), &a);
    for i in 0..32 {
        match m.try_entry(i).expect("lookup") {
            Entry::Occupied(_) => panic!("duplicate"),
            Entry::Vacant(e) => {
                assert_eq!(*e.key(), i);
                *e.try_insert(i).expect("insert") += 1;
            }
        }
    }
    for i in 0..32 {
        let e = m.try_entry(i).expect("lookup").and_modify(|v| *v += 1);
        assert_eq!(e.key(), &i);
        let Entry::Occupied(mut e) = e else {
            panic!("missing")
        };
        assert_eq!(e.get(), &(i + 2));
        assert_eq!(e.insert(9), i + 2);
        if i % 2 == 0 {
            assert_eq!(e.remove_entry(), (i, 9));
        } else {
            *e.into_mut() += 5;
        }
    }
    assert_eq!(m.keys().len(), 16);
    assert!(m.values().all(|&v| v == 14));
    for v in m.values_mut() {
        *v += 1;
    }
    let mut it = m.iter_mut();
    let (k, a) = it.next().expect("first");
    let (l, b) = it.next().expect("second");
    for (_, v) in it {
        *v = 1;
    }
    assert_ne!(k, l);
    *a += 1;
    *b += 1;
    assert_eq!(m.values().filter(|&&v| v == 16).count(), 2);
    assert_eq!(m.extract_if(|_, _| true).take(1).count(), 1);
    assert_eq!(m.len(), 15);
    m.clear();
    m.try_shrink_to_fit().expect("empty shrink");
    assert_eq!(m.capacity(), 0);
}

fn batches<B: Backend<u64>>() {
    let a = allocator();
    let gate = FaultInjectingAllocator::new(&a, NonZeroUsize::new(3));
    let builder = BuildHasherDefault::<Constant>::default();
    let mut map = HashMap::<u64, u64, _, _, B>::with_hasher_in(builder.clone(), &gate);
    let mut set = HashSet::<u64, _, _, B>::with_hasher_in(builder, &gate);
    assert_eq!(map.try_get_disjoint_mut([&0, &0]), Ok([None, None]));
    assert_eq!(set.get_many([&0]), [None]);
    assert_eq!(gate.requests_seen(), 0);

    // A one-off headroom request uses the same geometry and guarantee as reserve.
    let n = 32usize.checked_add(8).expect("headroom");
    map.try_reserve(n).expect("map reserve");
    set.try_reserve(n).expect("set reserve");
    for i in 0..n as u64 {
        map.try_insert(i, i).expect("map fill");
        set.try_insert(i).expect("set fill");
    }
    let keys = [&31, &99, &1, &31, &99];
    assert_eq!(
        map.get_many(keys),
        [Some(&31), None, Some(&1), Some(&31), None]
    );
    assert_eq!(set.get_many(keys), map.get_many(keys));
    assert_eq!(set.contains_many(keys), [true, false, true, true, false]);
    assert_eq!(
        map.try_get_disjoint_mut([&31, &99, &1, &99, &1, &31]),
        Err(DuplicateHit {
            first: 2,
            second: 4
        }),
    );
    let [Some(x), None, Some(y), Some(z), None] = map
        .try_get_disjoint_mut([&31, &99, &1, &0, &99])
        .expect("disjoint")
    else {
        panic!("incorrect hit pattern")
    };
    *x += *y;
    *y += *z + 1;
    *z = *x + *y;
    *x += *z;
    assert_eq!(
        map.get_many([&31, &1, &0]),
        [Some(&66), Some(&2), Some(&34)]
    );
    assert_eq!(map.remove(&1), Some(2));
    assert!(set.remove(&1));
    map.try_insert(101, 1001).expect("reuse");
    set.try_insert(101).expect("reuse");
    assert_eq!(gate.requests_seen(), 2);
    let grow = map.capacity();
    assert!(map.try_reserve(grow).is_err());
    for rehash in [false, true] {
        if rehash {
            map.try_reserve(grow).expect("retry");
            set.try_reserve(grow).expect("set grow");
        }
        assert_eq!(map.get_many([&1, &101]), [None, Some(&1001)]);
        assert_eq!(set.get_many([&1, &101]), [None, Some(&101)]);
        let [None, Some(v)] = map.try_get_disjoint_mut([&1, &101]).expect("fresh lookup") else {
            panic!("stale slot")
        };
        assert_eq!(*v, 1001);
    }
    let mut zst = HashMap::<u64, Marker, _, _, B>::with_hasher_in(Builder::default(), &a);
    zst.try_insert(7, Marker).expect("first ZST");
    zst.try_insert(8, Marker).expect("second ZST");
    let [Some(x), Some(y)] = zst.try_get_disjoint_mut([&7, &8]).expect("distinct ZSTs") else {
        panic!("missing ZST")
    };
    swap(x, y);
    assert_eq!(
        zst.try_get_disjoint_mut([&8, &8])
            .expect_err("repeated ZST"),
        DuplicateHit {
            first: 0,
            second: 1
        }
    );
}

#[test]
fn full_batch_retains_distinct_slots_across_word_collisions() {
    const WIDTH: usize = usize::BITS as usize + 3;
    let a = allocator();
    let mut map = HashMap::<u64, u64, _, _>::with_hasher_in(Builder::default(), &a);
    map.try_reserve(WIDTH).expect("reserve");
    let keys = array::from_fn::<_, WIDTH, _>(|i| i as u64);
    for &key in &keys {
        map.try_insert(key, key).expect("fill");
    }

    // More hits than bits in one machine word force at least one collision.
    let mut values = map
        .try_get_disjoint_mut(keys.each_ref())
        .expect("all physical slots distinct");
    for value in values.iter_mut().rev() {
        **value.as_mut().expect("present") += 7;
    }
    for (key, value) in keys.iter().zip(values) {
        assert_eq!(*value.expect("present"), key + 7);
    }

    let mut requests = keys.each_ref();
    requests[1] = &u64::MAX;
    requests[2] = &u64::MAX;
    requests[WIDTH - 2] = requests[3];
    requests[WIDTH - 1] = requests[0];
    assert_eq!(
        map.try_get_disjoint_mut(requests),
        Err(DuplicateHit {
            first: 3,
            second: WIDTH - 2,
        })
    );
    assert_eq!(
        map.try_get_disjoint_mut([&u64::MAX; WIDTH]),
        Ok([const { None }; WIDTH])
    );
    assert_eq!(
        map.get_many(keys.each_ref()).map(|v| v.copied()),
        keys.map(|k| Some(k + 7))
    );
}

#[test]
fn batch_queries_use_slots_not_hashes_or_addresses() {
    batches::<Swiss>();
    #[cfg(feature = "tpht-chained")]
    batches::<TphtChained>();
}

#[test]
fn broken_equality_cannot_alias_the_same_value() {
    let a = allocator();
    let mut map =
        HashMap::<Broken, _, _, _>::with_hasher_in(BuildHasherDefault::<Constant>::default(), &a);
    map.try_insert(Broken(0), 41).expect("insert");
    let keys = [&Broken(1), &Broken(2)];
    assert_ne!(keys[0], keys[1]);
    assert_eq!(map.get_many(keys), [Some(&41), Some(&41)]);
    assert_eq!(
        map.try_get_disjoint_mut(keys),
        Err(DuplicateHit {
            first: 0,
            second: 1
        })
    );
    let panic = catch_unwind(AssertUnwindSafe(|| {
        let _ = map.try_get_disjoint_mut([&Broken(1), &Broken(u8::MAX)]);
    }));
    assert!(panic.is_err());
    assert_eq!(map.get(&Broken(0)), Some(&41));
}

#[test]
fn swiss_semantics() {
    compare::<Swiss>();
}

#[test]
fn swiss_colliding_keys_and_filters() {
    collision::<Swiss>();
}

#[test]
fn swiss_borrowed_matches_cross_deleted_groups_and_preceding_empty_lanes() {
    let a = allocator();
    let builder = BuildHasherDefault::<Constant>::default();
    let mut map = HashMap::<String, u32, _, _>::with_hasher_in(builder.clone(), &a);
    let mut set = HashSet::<String, _, _>::with_hasher_in(builder, &a);
    // Two groups. The constant hash starts in the last group, then wraps.
    map.try_reserve(28).expect("map");
    set.try_reserve(28).expect("set");
    for i in 0..24 {
        map.try_insert(i.to_string(), i).expect("insert");
        set.try_insert(i.to_string()).expect("insert");
    }
    // All lanes in the first group are now tombstones. In the second
    // group the first lane is EMPTY, followed by seven matching tags.
    for i in 0..=16 {
        let key = i.to_string();
        assert_eq!(map.remove(key.as_str()), Some(i));
        assert!(set.remove(key.as_str()));
    }
    let (key, value) = map.get_key_value("23").expect("map hit");
    let member = set.get("23").expect("set hit");
    assert_eq!(*value, 23);
    assert_eq!(key, "23");
    assert_eq!(member, "23");
    assert!(
        map.iter()
            .any(|(k, v)| ptr::eq(k, key) && ptr::eq(v, value))
    );
    assert!(set.iter().any(|k| ptr::eq(k, member)));
    assert_eq!(map.get_many(["16", "17", "24"]), [None, Some(&17), None]);
    assert!(!set.contains("16"));
    assert!(set.contains("17"));
    assert!(set.get("24").is_none());
    #[cfg(feature = "diagnostics")]
    for (query, count) in [("17", 1), ("23", 7), ("24", 7)] {
        let work = map.probe(query);
        assert_eq!(work, set.probe(query));
        assert_eq!(work.groups, 2);
        assert_eq!(work.comparisons, count);
    }
}

#[test]
fn swiss_entries_mutation_and_early_stop() {
    entries::<Swiss>();
}

#[cfg(feature = "tpht-chained")]
#[test]
fn chained_semantics() {
    compare::<TphtChained>();
}

#[cfg(feature = "tpht-chained")]
#[test]
fn chained_colliding_keys_and_filters() {
    collision::<TphtChained>();
}

#[cfg(feature = "tpht-chained")]
#[test]
fn chained_entries_mutation_and_early_stop() {
    entries::<TphtChained>();
}

#[test]
fn owned_and_borrowed_keys_across_domains() {
    let a = allocator();
    let b = allocator();
    let hs = Builder::default();
    let mut m = HashMap::<_, _, _, _>::with_hasher_in(hs.clone(), &a);
    let k = Owned::try_from_str_in("索引", &a).expect("own");
    assert!(k == Owned::try_from_str_in("索引", &b).expect("own"));
    assert_eq!(hs.hash_one(&k), hs.hash_one("索引"));
    m.try_insert(k, 9).ok().expect("insert string");
    assert_eq!(m.get("索引"), Some(&9));
    assert_eq!(m.get_many(["索引", "missing"]), [Some(&9), None]);
    let [Some(v)] = m.try_get_disjoint_mut(["索引"]).expect("borrowed") else {
        panic!("missing string")
    };
    *v = 11;
    assert_eq!(m.get("索引"), Some(&11));
    let mut s = HashSet::<_, _, _>::with_hasher_in(hs.clone(), &b);
    let arr = Array::try_from_borrowed_in(&[2, 5, 7][..], &a)
        .ok()
        .expect("own");
    assert!(
        arr == Array::try_from_borrowed_in(&[2, 5, 7][..], &b)
            .ok()
            .expect("own")
    );
    assert_eq!(hs.hash_one(&arr), hs.hash_one(&[2, 5, 7][..]));
    s.try_insert(arr).ok().expect("insert slice");
    assert!(s.contains(&[2, 5, 7][..]));
    let keys = [&[2, 5, 7][..], &[][..], &[2, 5, 7][..]];
    let [Some(x), None, Some(y)] = s.get_many(keys) else {
        panic!("missing slice")
    };
    assert!(ptr::eq(x, y) && ptr::eq(x, s.iter().next().expect("stored key")));
    assert_eq!(s.contains_many(keys), [true, false, true]);
    assert!(s.remove(&[2, 5, 7][..]));
}

#[test]
fn arena_backed_set_operations() {
    let mut buf = [MaybeUninit::uninit(); 16384];
    let req =
        AllocRequest::try_new(Layout::from_size_align(8192, 8).expect("layout")).expect("request");
    let arena = Arena::try_new_in(BufferSource::new(&mut buf), req, Bump)
        .ok()
        .expect("arena");
    let b = allocator();
    let mut left = HashSet::<u64, _, _>::with_hasher_in(Builder::default(), &arena);
    TryExtend::try_extend(&mut left, &mut (0..20)).expect("left");
    #[cfg(feature = "tpht-chained")]
    type Other = TphtChained;
    #[cfg(not(feature = "tpht-chained"))]
    type Other = Swiss;
    let mut right =
        HashSet::<u64, _, _, Other>::with_hasher_in(BuildHasherDefault::<Constant>::default(), &b);
    right.try_extend(&mut (10..30)).expect("right");
    assert_eq!(
        left.union(&right).copied().collect::<BTreeSet<_>>(),
        (0..30).collect()
    );
    assert_eq!(
        left.intersection(&right).copied().collect::<BTreeSet<_>>(),
        (10..20).collect()
    );
    assert_eq!(left.difference(&right).count(), 10);
    assert_eq!(left.symmetric_difference(&right).count(), 20);
    assert_eq!(right.symmetric_difference(&left).count(), 20);
    assert!(!left.is_subset(&right));
    assert!(!left.is_disjoint(&right));
    assert_eq!(left.extract_if(|k| *k < 10).count(), 10);
    assert!(left.is_subset(&right));
    assert_eq!(left.symmetric_difference(&right).count(), 10);
    assert_eq!(right.symmetric_difference(&left).count(), 10);
    assert_eq!(left.union(&right).count(), 20);
    assert_eq!(right.union(&left).count(), 20);
    left.retain(|k| *k < 10);
    assert!(left.is_disjoint(&right));
}

#[cfg(feature = "panic-api")]
#[test]
fn opt_in_conveniences_preserve_identity() {
    let a = allocator();
    let mut m = HashMap::<u64, u64, _, _>::with_hasher_in(Builder::default(), &a);
    m.extend([(1, 1), (2, 2)]);
    *m.try_entry(1)
        .expect("lookup")
        .or_insert_with(|| panic!("unused")) += 1;
    assert_eq!(m[&1], 2);
    assert_eq!(*m.try_entry(3).expect("lookup").or_default(), 0);
    let mut s = HashSet::<u64, _, _>::with_hasher_in(Builder::default(), &a);
    s.extend([1, 2, 3]);
    assert_eq!(s.insert(2), SetInsertOutcome::AlreadyPresent(2));
}

thread_local! {
    static BUILDS: Cell<usize> = const { Cell::new(0) };
}

struct Counted(usize);

impl Default for Counted {
    fn default() -> Self {
        let id = BUILDS.get() + 1;
        BUILDS.set(id);
        Self(id)
    }
}

impl BuildHasher for Counted {
    type Hasher = Constant;

    fn build_hasher(&self) -> Self::Hasher {
        Constant
    }
}

struct Explicit(u64);

impl BuildHasher for Explicit {
    type Hasher = DefaultHasher;

    fn build_hasher(&self) -> Self::Hasher {
        let mut hasher = DefaultHasher::new();
        hasher.write_u64(self.0);
        hasher
    }
}

fn builder_lifetime<B: Backend<u64>>() {
    let domain = allocator();
    let mut map = HashMap::<u64, u64, _, _, B>::with_hasher_in(Explicit(7), &domain);
    map.try_extend(&mut [(1, 1)].into_iter())
        .expect("explicit map");
    let mut set = HashSet::<u64, _, _, B>::with_hasher_in(Explicit(8), &domain);
    set.try_extend(&mut [1].into_iter()).expect("explicit set");
    map.try_extend(&mut [(1, 2)].into_iter()).expect("replace");
    set.try_extend(&mut [2].into_iter()).expect("append");
    #[cfg(feature = "panic-api")]
    {
        map.extend([(1, 2)]);
        set.extend([2]);
    }
    assert_eq!(map.get(&1), Some(&2));
    assert!(set.contains(&2));
    assert_eq!(map.hasher().0, 7);
    assert_eq!(set.hasher().0, 8);
}

fn recover_collisions<B: Backend<u64>>() {
    let mut probe = HashMap::<u64, u64, _, _, B>::with_hasher_in(Explicit(0), allocator());
    probe.try_insert(0, 0).expect("first block");
    let count = 2 * (probe.capacity() as u64 + 1);
    drop(probe);
    let pairs: Vec<_> = (0..count).map(|i| (i / 2, i)).collect();
    let keys: Vec<_> = pairs.iter().map(|&(k, _)| k).collect();

    macro_rules! sweep {
        ($ty:ty, $items:expr, $verify:expr) => {{
            let run = |request| {
                let domain = allocator();
                let alloc = FaultInjectingAllocator::new(&domain, NonZeroUsize::new(request));
                let before = BUILDS.get();
                let read = Cell::new(0_usize);
                let source = $items.iter().copied().inspect(|_| read.set(read.get() + 1));
                let result = <$ty>::try_from_iter_in(source, &alloc);
                assert_eq!(result.is_err(), request != 0);
                let table = match result {
                    Ok(table) => table,
                    Err(error) => {
                        let parts = error.into_parts();
                        let failed = read.get() - 1;
                        assert_eq!(parts.failed, $items[failed]);
                        assert_eq!(parts.partial.hasher().0, before + 1);
                        let mut table = parts.partial;
                        assert_eq!(table.len(), failed.div_ceil(2));
                        let mut pending = once(parts.failed).chain(parts.remaining);
                        table
                            .try_extend(&mut pending)
                            .expect("resume existing table");
                        table
                    }
                };
                assert_eq!(read.get(), $items.len());
                assert_eq!(BUILDS.get(), before + 1);
                assert_eq!(table.hasher().0, before + 1);
                assert_eq!(table.len(), count as usize / 2);
                for i in 0..count / 2 {
                    ($verify)(&table, i);
                }
                drop(table);
                assert_eq!(domain.inspect_stats().live_blocks(), Some(0));
                alloc.requests_seen()
            };
            let total = run(0);
            assert!(total >= 3);
            for fail in 1..=total {
                run(fail);
            }
        }};
    }
    sweep!(
        HashMap<u64, u64, _, Counted, B>,
        pairs,
        |map: &HashMap<u64, u64, _, Counted, B>, i| assert_eq!(map.get(&i), Some(&(i * 2 + 1)))
    );
    sweep!(
        HashSet<u64, _, Counted, B>,
        keys,
        |set: &HashSet<u64, _, Counted, B>, i| assert!(set.contains(&i))
    );
}

#[test]
fn iterator_construction_reuses_the_selected_builder_even_after_rehash_failure() {
    builder_lifetime::<Swiss>();
    recover_collisions::<Swiss>();
    #[cfg(feature = "tpht-chained")]
    {
        builder_lifetime::<TphtChained>();
        recover_collisions::<TphtChained>();
    }
}

#[test]
fn union_counts_unvisited_keys_and_keeps_left_identity() {
    let a = allocator();
    let mut left = HashSet::<u64, _, _>::with_hasher_in(Builder::default(), &a);
    let mut right =
        HashSet::<u64, _, _>::with_hasher_in(BuildHasherDefault::<Constant>::default(), &a);
    right.try_extend(&mut (10..42)).expect("right");
    assert_eq!(left.union(&right).count(), 32);
    assert_eq!(right.union(&left).count(), 32);
    left.try_extend(&mut (0..16)).expect("left");
    let expected: Vec<_> = left.iter().chain(right.difference(&left)).collect();
    assert_eq!(expected.len(), 42);
    for n in [0, 1, 15, 16, 17, 41, 42] {
        let mut it = left.union(&right);
        for key in &expected[..n] {
            assert!(ptr::eq(it.next().expect("next"), *key));
        }
        let (low, high) = it.size_hint();
        assert!(low <= 42 - n && high.expect("upper bound") >= 42 - n);
        assert_eq!(it.count(), 42 - n);
    }
    assert_eq!(right.union(&left).count(), 42);
    assert_eq!(left.union(&left).count(), 16);
    left.try_reserve(128).expect("sparse");
    assert_eq!(left.union(&right).count(), 42);
}

struct RejectOnce<'a>(&'a Cell<bool>);

impl BuildHasher for RejectOnce<'_> {
    type Hasher = Constant;

    fn build_hasher(&self) -> Constant {
        assert!(!self.0.replace(false), "injected builder panic");
        Constant
    }
}

#[test]
fn union_does_not_restart_after_a_panicking_lookup() {
    let a = allocator();
    let reject = Cell::new(false);
    let mut left = HashSet::<u64, _, _>::with_hasher_in(RejectOnce(&reject), &a);
    let mut right = HashSet::<u64, _, _>::with_hasher_in(Builder::default(), &a);
    left.try_insert(0).expect("left");
    right.try_extend(&mut (1..5)).expect("right");
    reject.set(true);
    let mut union = left.union(&right);
    assert_eq!(union.next(), Some(&0));
    assert!(reject.get());
    assert!(catch_unwind(AssertUnwindSafe(|| union.next())).is_err());
    assert_eq!(union.count(), 3);
    assert_eq!(left.union(&right).count(), 5);
}

#[test]
fn symmetric_difference_counts_only_unconsumed_keys() {
    let a = allocator();
    let mut left = HashSet::<u64, _, _>::with_hasher_in(Builder::default(), &a);
    let mut right =
        HashSet::<u64, _, _>::with_hasher_in(BuildHasherDefault::<Constant>::default(), &a);
    assert_eq!(left.symmetric_difference(&right).count(), 0);
    left.try_extend(&mut (0..8)).expect("left");
    assert_eq!(left.symmetric_difference(&right).count(), 8);
    assert_eq!(right.symmetric_difference(&left).count(), 8);
    left.try_reserve(512).expect("sparse left");
    right.try_extend(&mut (4..16)).expect("right");
    assert_eq!(left.symmetric_difference(&left).count(), 0);
    assert_eq!(right.symmetric_difference(&left).count(), 12);
    let expected: Vec<_> = left
        .difference(&right)
        .chain(right.difference(&left))
        .collect();
    assert_eq!(expected.len(), 12);
    for n in 0..=expected.len() {
        let mut it = left.symmetric_difference(&right);
        for key in &expected[..n] {
            assert!(ptr::eq(it.next().expect("next"), *key));
        }
        assert_eq!(it.count(), expected.len() - n);
    }
    // Compare addresses rather than key equality to check the stored representative.
    let addresses = left
        .symmetric_difference(&right)
        .fold(Vec::new(), |mut v, key| {
            v.push(ptr::from_ref(key));
            v
        });
    assert_eq!(
        addresses,
        expected.into_iter().map(ptr::from_ref).collect::<Vec<_>>()
    );
}

#[test]
fn symmetric_difference_count_does_not_restart_after_a_panicking_lookup() {
    let a = allocator();
    let reject = Cell::new(false);
    let mut left = HashSet::<u64, _, _>::with_hasher_in(Builder::default(), &a);
    let mut right = HashSet::<u64, _, _>::with_hasher_in(RejectOnce(&reject), &a);
    left.try_extend(&mut (0..4)).expect("left");
    right.try_extend(&mut (5..8)).expect("right");
    let mut it = left.symmetric_difference(&right);
    reject.set(true);
    assert!(catch_unwind(AssertUnwindSafe(|| it.next())).is_err());
    assert_eq!(it.count(), 6);
    assert_eq!(left.symmetric_difference(&right).count(), 7);
}

#[test]
fn symmetric_difference_fresh_count_probes_only_the_other_builder() {
    let domain = allocator();
    let reject = Cell::new(false);
    let mut few = HashSet::<u64, _, _>::with_hasher_in(RejectOnce(&reject), &domain);
    let mut many = HashSet::<u64, _, _>::with_hasher_in(Builder::default(), &domain);
    few.try_extend(&mut (3..7)).expect("few");
    many.try_extend(&mut (4..32)).expect("many");
    // An unconsumed count may choose the smaller set independently of
    // argument order, but it must hash with the *probed* set's builder.
    reject.set(true);
    assert_eq!(few.symmetric_difference(&many).count(), 26);
    assert_eq!(many.symmetric_difference(&few).count(), 26);
    assert!(reject.get());
}
