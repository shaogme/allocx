use std::{
    collections::BTreeMap as StdMap, fmt::Debug, hint::black_box, mem::size_of, time::Instant,
};

use allocx::bplus::{BPlusTreeMap, BPlusTreeSet};
use allocx::btree::BTreeMap as AllocxMap;

use crate::{
    common::{Harness, SystemAllocator},
    options::TreeImplementation,
    statistics::Statistics,
    workset::{CostlyKey, WideKey, WideValue},
};

pub(super) struct TreeOperations<F, G, H> {
    standard: F,
    btree: G,
    bplus: H,
}

impl<F, G, H> TreeOperations<F, G, H> {
    pub(super) fn new(standard: F, btree: G, bplus: H) -> Self {
        Self {
            standard,
            btree,
            bplus,
        }
    }
}

impl<F, G, H> TreeOperations<F, G, H>
where
    F: FnMut() -> u128,
    G: FnMut() -> u128,
    H: FnMut() -> u128,
{
    pub(super) fn run(self, harness: &Harness, workload: &str, implementation: TreeImplementation) {
        match implementation {
            TreeImplementation::Btree => harness.run_pair(workload, self.standard, self.btree),
            TreeImplementation::Bplus => harness.run_pair(workload, self.standard, self.bplus),
        }
    }
}

pub(super) struct RandomInputs;

const QUERY_ITEMS: usize = 4_096;

impl RandomInputs {
    pub(super) fn shuffled_entries<K: Copy, V: Copy>(entries: &[(K, V)], seed: u64) -> Vec<(K, V)> {
        let mut result = entries.to_vec();
        let mut state = seed;
        for index in (1..result.len()).rev() {
            let other = Statistics::next_random(&mut state) as usize % (index + 1);
            result.swap(index, other);
        }
        result
    }

    pub(super) fn shuffled_values<T: Copy>(values: &[T], seed: u64) -> Vec<T> {
        let mut result = values.to_vec();
        let mut state = seed;
        for index in (1..result.len()).rev() {
            let other = Statistics::next_random(&mut state) as usize % (index + 1);
            result.swap(index, other);
        }
        result
    }

    pub(super) fn evenly_spaced_values<T: Copy>(values: &[T], count: usize) -> Vec<T> {
        if count == 0 {
            return Vec::new();
        }
        (0..count)
            .map(|index| values[index.saturating_mul(values.len()) / count])
            .collect()
    }

    pub(super) fn evenly_spaced_indices(items: usize, count: usize) -> Vec<usize> {
        if count == 0 {
            return Vec::new();
        }
        (0..count)
            .map(|index| index.saturating_mul(items) / count)
            .collect()
    }

    pub(super) fn skewed_values<T: Copy>(values: &[T], count: usize, seed: u64) -> Vec<T> {
        let hot_count = values.len().div_ceil(100).max(1);
        let mut state = seed;
        (0..count)
            .map(|_| {
                let selector = Statistics::next_random(&mut state);
                let index = if selector.is_multiple_of(10) {
                    Statistics::next_random(&mut state) as usize % values.len()
                } else {
                    Statistics::next_random(&mut state) as usize % hot_count
                };
                values[index]
            })
            .collect()
    }
}

struct TypedMapInput<'a, K, V> {
    label: &'a str,
    order: &'a str,
    entries: &'a [(K, V)],
    hit_queries: [(&'a str, &'a [K]); 3],
    misses: &'a [K],
}

pub(super) struct TypedWorkloads;

impl TypedWorkloads {
    fn run_pair<F, G, H>(
        harness: &Harness,
        workload: &str,
        implementation: TreeImplementation,
        operations: TreeOperations<F, G, H>,
    ) where
        F: FnMut() -> u128,
        G: FnMut() -> u128,
        H: FnMut() -> u128,
    {
        operations.run(harness, workload, implementation);
    }

    pub(super) fn run_wide_key_value(
        harness: &Harness,
        implementation: TreeImplementation,
        size: usize,
    ) {
        let size_u32 = u32::try_from(size).expect("wide-key benchmark size fits u32");
        let entries: Vec<(WideKey, WideValue)> = (0..size_u32)
            .map(|index| (WideKey::from_index(index), WideValue::from_index(index)))
            .collect();
        let all_hits: Vec<WideKey> = entries.iter().map(|entry| entry.0).collect();
        let hits = RandomInputs::evenly_spaced_values(&all_hits, QUERY_ITEMS.min(entries.len()));
        let random_hits = RandomInputs::shuffled_values(&hits, harness.seed() ^ 0x4849_5452);
        let skewed_hot_hits =
            RandomInputs::skewed_values(&all_hits, hits.len(), harness.seed() ^ 0x484f_5453);
        let misses: Vec<WideKey> =
            RandomInputs::evenly_spaced_indices(entries.len(), QUERY_ITEMS.min(entries.len()))
                .into_iter()
                .map(|index| WideKey::from_miss_index(index as u32))
                .collect();
        Self::run_typed_map_case(
            harness,
            TypedMapInput {
                label: "wide-key-value",
                order: "ascending",
                entries: &entries,
                hit_queries: [
                    ("sequential", &hits),
                    ("random", &random_hits),
                    ("skewed-hot", &skewed_hot_hits),
                ],
                misses: &misses,
            },
            implementation,
        );
        let random = RandomInputs::shuffled_entries(&entries, harness.seed());
        Self::run_typed_map_case(
            harness,
            TypedMapInput {
                label: "wide-key-value",
                order: "random",
                entries: &random,
                hit_queries: [
                    ("sequential", &hits),
                    ("random", &random_hits),
                    ("skewed-hot", &skewed_hot_hits),
                ],
                misses: &misses,
            },
            implementation,
        );
    }

    pub(super) fn run_costly_ord(
        harness: &Harness,
        implementation: TreeImplementation,
        size: usize,
    ) {
        let entries: Vec<(CostlyKey, WideValue)> = (0..size as u32)
            .map(|value| (CostlyKey::from_index(value), WideValue::from_index(value)))
            .collect();
        let all_hits: Vec<CostlyKey> = entries.iter().map(|entry| entry.0).collect();
        let hits = RandomInputs::evenly_spaced_values(&all_hits, QUERY_ITEMS.min(entries.len()));
        let random_hits = RandomInputs::shuffled_values(&hits, harness.seed() ^ 0x4849_5452);
        let skewed_hot_hits =
            RandomInputs::skewed_values(&all_hits, hits.len(), harness.seed() ^ 0x484f_5453);
        let misses: Vec<CostlyKey> =
            RandomInputs::evenly_spaced_indices(entries.len(), QUERY_ITEMS.min(entries.len()))
                .into_iter()
                .map(|index| CostlyKey::from_miss_index(index as u32))
                .collect();
        Self::run_typed_map_case(
            harness,
            TypedMapInput {
                label: "costly-ord",
                order: "ascending",
                entries: &entries,
                hit_queries: [
                    ("sequential", &hits),
                    ("random", &random_hits),
                    ("skewed-hot", &skewed_hot_hits),
                ],
                misses: &misses,
            },
            implementation,
        );
        let random = RandomInputs::shuffled_entries(&entries, harness.seed());
        Self::run_typed_map_case(
            harness,
            TypedMapInput {
                label: "costly-ord",
                order: "random",
                entries: &random,
                hit_queries: [
                    ("sequential", &hits),
                    ("random", &random_hits),
                    ("skewed-hot", &skewed_hot_hits),
                ],
                misses: &misses,
            },
            implementation,
        );
    }

    fn run_typed_map_case<K, V>(
        harness: &Harness,
        input: TypedMapInput<'_, K, V>,
        implementation: TreeImplementation,
    ) where
        K: Copy + Debug + Ord,
        V: Copy + Debug,
    {
        let label = format!(
            "{}/{}/key-{}-bytes/value-{}-bytes",
            implementation.name(),
            input.label,
            size_of::<K>(),
            size_of::<V>()
        );
        let name = format!("{label}/insert-{}/{}", input.order, input.entries.len());
        Self::run_pair(
            harness,
            &name,
            implementation,
            TreeOperations::new(
                || std_map_typed_insert(input.entries),
                || allocx_map_typed_insert(input.entries),
                || bplus_map_typed_insert(input.entries),
            ),
        );
        let standard_lookup_map: StdMap<K, V> = input.entries.iter().copied().collect();
        match implementation {
            TreeImplementation::Btree => {
                let mut allocx_map = AllocxMap::new_in(SystemAllocator::new());
                for (key, value) in input.entries {
                    allocx_map
                        .try_insert(*key, *value)
                        .expect("typed BTreeMap lookup setup");
                }
                for (query_order, queries) in input.hit_queries {
                    let name = format!(
                        "{label}/lookup-hit/{query_order}/insert-{}/items-{}/queries-{}",
                        input.order,
                        input.entries.len(),
                        queries.len()
                    );
                    run_typed_query_pair(
                        harness,
                        &name,
                        || std_map_typed_lookup(&standard_lookup_map, queries),
                        || allocx_map_typed_lookup(&allocx_map, queries),
                    );
                }
                let name = format!(
                    "{label}/lookup-miss/{}/items-{}/queries-{}",
                    input.order,
                    input.entries.len(),
                    input.misses.len()
                );
                run_typed_query_pair(
                    harness,
                    &name,
                    || std_map_typed_lookup(&standard_lookup_map, input.misses),
                    || allocx_map_typed_lookup(&allocx_map, input.misses),
                );
            }
            TreeImplementation::Bplus => {
                let mut allocx_map = BPlusTreeMap::new_in(SystemAllocator::new());
                for (key, value) in input.entries {
                    allocx_map
                        .try_insert(*key, *value)
                        .expect("typed BPlusTreeMap lookup setup");
                }
                for (query_order, queries) in input.hit_queries {
                    let name = format!(
                        "{label}/lookup-hit/{query_order}/insert-{}/items-{}/queries-{}",
                        input.order,
                        input.entries.len(),
                        queries.len()
                    );
                    run_typed_query_pair(
                        harness,
                        &name,
                        || std_map_typed_lookup(&standard_lookup_map, queries),
                        || bplus_map_typed_lookup(&allocx_map, queries),
                    );
                }
                let name = format!(
                    "{label}/lookup-miss/{}/items-{}/queries-{}",
                    input.order,
                    input.entries.len(),
                    input.misses.len()
                );
                run_typed_query_pair(
                    harness,
                    &name,
                    || std_map_typed_lookup(&standard_lookup_map, input.misses),
                    || bplus_map_typed_lookup(&allocx_map, input.misses),
                );
            }
        }
        let sequential_removals: Vec<K> = input.entries.iter().map(|entry| entry.0).collect();
        let random_removals = RandomInputs::shuffled_values(&sequential_removals, harness.seed());
        for (remove_order, removals) in [
            ("sequential", sequential_removals.as_slice()),
            ("random", random_removals.as_slice()),
        ] {
            let name = format!(
                "{label}/remove-{remove_order}/insert-{}/{}",
                input.order,
                removals.len()
            );
            Self::run_pair(
                harness,
                &name,
                implementation,
                TreeOperations::new(
                    || std_map_typed_remove(input.entries, removals),
                    || allocx_map_typed_remove(input.entries, removals),
                    || bplus_map_typed_remove(input.entries, removals),
                ),
            );
        }
    }
}

fn run_typed_query_pair<F, G>(harness: &Harness, workload: &str, standard: F, allocx: G)
where
    F: FnMut() -> u128,
    G: FnMut() -> u128,
{
    harness.run_pair(workload, standard, allocx);
}

fn std_map_typed_insert<K, V>(entries: &[(K, V)]) -> u128
where
    K: Copy + Ord,
    V: Copy,
{
    let mut map = StdMap::new();
    let start = Instant::now();
    for (key, value) in entries {
        map.insert(*key, *value);
    }
    black_box(&map);
    start.elapsed().as_nanos()
}

fn allocx_map_typed_insert<K, V>(entries: &[(K, V)]) -> u128
where
    K: Copy + Debug + Ord,
    V: Copy + Debug,
{
    let mut map = AllocxMap::new_in(SystemAllocator::new());
    let start = Instant::now();
    for (key, value) in entries {
        map.try_insert(*key, *value).expect("typed BTreeMap insert");
    }
    black_box(&map);
    start.elapsed().as_nanos()
}

fn std_map_typed_lookup<K, V>(map: &StdMap<K, V>, queries: &[K]) -> u128
where
    K: Copy + Ord,
    V: Copy,
{
    let start = Instant::now();
    for query in queries {
        black_box(map.get(query));
    }
    start.elapsed().as_nanos()
}

fn allocx_map_typed_lookup<K, V>(map: &AllocxMap<K, V, SystemAllocator>, queries: &[K]) -> u128
where
    K: Copy + Debug + Ord,
    V: Copy + Debug,
{
    let start = Instant::now();
    for query in queries {
        black_box(map.get(query));
    }
    start.elapsed().as_nanos()
}

fn bplus_map_typed_lookup<K, V>(map: &BPlusTreeMap<K, V, SystemAllocator>, queries: &[K]) -> u128
where
    K: Copy + Debug + Ord,
    V: Copy + Debug,
{
    let start = Instant::now();
    for query in queries {
        black_box(map.get(query));
    }
    start.elapsed().as_nanos()
}

fn std_map_typed_remove<K, V>(entries: &[(K, V)], removals: &[K]) -> u128
where
    K: Copy + Ord,
    V: Copy,
{
    let mut map: StdMap<K, V> = entries.iter().copied().collect();
    let start = Instant::now();
    for key in removals {
        black_box(map.remove_entry(key));
    }
    black_box(map.len());
    start.elapsed().as_nanos()
}

fn allocx_map_typed_remove<K, V>(entries: &[(K, V)], removals: &[K]) -> u128
where
    K: Copy + Debug + Ord,
    V: Copy + Debug,
{
    let mut map = AllocxMap::new_in(SystemAllocator::new());
    for (key, value) in entries {
        map.try_insert(*key, *value)
            .expect("typed BTreeMap removal setup");
    }
    let start = Instant::now();
    for key in removals {
        black_box(map.remove_entry(key));
    }
    black_box(map.len());
    start.elapsed().as_nanos()
}

impl TypedWorkloads {
    pub(super) fn bplus_map_insert(keys: &[u32]) -> u128 {
        let mut map = BPlusTreeMap::new_in(SystemAllocator::new());
        let start = Instant::now();
        for key in keys {
            map.try_insert(*key, key.wrapping_mul(17))
                .expect("BPlusTreeMap insert");
        }
        black_box(&map);
        start.elapsed().as_nanos()
    }

    pub(super) fn bplus_set_insert(keys: &[u32]) -> u128 {
        let mut set = BPlusTreeSet::new_in(SystemAllocator::new());
        let start = Instant::now();
        for key in keys {
            set.try_insert(*key).expect("BPlusTreeSet insert");
        }
        black_box(&set);
        start.elapsed().as_nanos()
    }

    pub(super) fn bplus_map_lookup(
        map: &BPlusTreeMap<u32, u32, SystemAllocator>,
        queries: &[u32],
    ) -> u128 {
        let start = Instant::now();
        for key in queries {
            black_box(map.get(key));
        }
        start.elapsed().as_nanos()
    }

    pub(super) fn bplus_set_lookup(
        set: &BPlusTreeSet<u32, SystemAllocator>,
        queries: &[u32],
    ) -> u128 {
        let start = Instant::now();
        for key in queries {
            black_box(set.get(key));
        }
        start.elapsed().as_nanos()
    }

    pub(super) fn bplus_map_remove(contents: &[u32], removals: &[u32]) -> u128 {
        let mut map = BPlusTreeMap::new_in(SystemAllocator::new());
        for key in contents {
            map.try_insert(*key, *key).expect("BPlusTreeMap setup");
        }
        let start = Instant::now();
        for key in removals {
            black_box(map.remove_entry(key));
        }
        black_box(map.len());
        start.elapsed().as_nanos()
    }

    pub(super) fn bplus_set_remove(contents: &[u32], removals: &[u32]) -> u128 {
        let mut set = BPlusTreeSet::new_in(SystemAllocator::new());
        for key in contents {
            set.try_insert(*key).expect("BPlusTreeSet setup");
        }
        let start = Instant::now();
        for key in removals {
            black_box(set.take(key));
        }
        black_box(set.len());
        start.elapsed().as_nanos()
    }
}

fn bplus_map_typed_insert<K, V>(entries: &[(K, V)]) -> u128
where
    K: Copy + Debug + Ord,
    V: Copy + Debug,
{
    let mut map = BPlusTreeMap::new_in(SystemAllocator::new());
    let start = Instant::now();
    for (key, value) in entries {
        map.try_insert(*key, *value)
            .expect("typed BPlusTreeMap insert");
    }
    black_box(&map);
    start.elapsed().as_nanos()
}

fn bplus_map_typed_remove<K, V>(entries: &[(K, V)], removals: &[K]) -> u128
where
    K: Copy + Debug + Ord,
    V: Copy + Debug,
{
    let mut map = BPlusTreeMap::new_in(SystemAllocator::new());
    for (key, value) in entries {
        map.try_insert(*key, *value)
            .expect("typed BPlusTreeMap removal setup");
    }
    let start = Instant::now();
    for key in removals {
        black_box(map.remove_entry(key));
    }
    black_box(map.len());
    start.elapsed().as_nanos()
}
