use std::{
    collections::{BTreeMap as StdMap, BTreeSet as StdSet, HashMap},
    fmt::Debug,
    hint::black_box,
    marker::PhantomData,
    mem::size_of,
    time::Instant,
};

use allocx::{
    bplus::{BPlusTreeMap, BPlusTreeSet},
    btree::{BTreeMap, BTreeSet},
};

use crate::{
    common::{Harness, SystemAllocator},
    options::TreeImplementation,
    workset::{WideKey, WideValue, WorkloadPlan},
};

const MUTATION_ITEMS: usize = 512;
const QUERY_ITEMS: usize = 4_096;

struct MapInput<K, V> {
    entries: Vec<(K, V)>,
    hit_queries: Vec<(&'static str, Vec<K>)>,
    misses: Vec<K>,
    insertions: Vec<(K, V)>,
    removals: Vec<(K, V)>,
    update_removals: Vec<(K, V)>,
    update_insertions: Vec<(K, V)>,
}

struct SetInput<K> {
    entries: Vec<K>,
    hit_queries: Vec<(&'static str, Vec<K>)>,
    misses: Vec<K>,
    insertions: Vec<K>,
    removals: Vec<K>,
    update_removals: Vec<K>,
    update_insertions: Vec<K>,
}

trait LayoutKey: Copy + Debug + Ord {
    fn from_index(index: u32) -> Self;
    fn from_miss_index(index: u32) -> Self;
}

trait LayoutValue: Copy + Debug {
    fn from_index(index: u32) -> Self;
    fn observe(&self) -> u64;
}

pub(super) struct Suite;

struct AllocxMap<K, V, M> {
    inner: M,
    marker: PhantomData<(K, V)>,
}

struct AllocxSet<K, S> {
    inner: S,
    marker: PhantomData<K>,
}

trait MapOperations<K, V> {
    fn new() -> Self;
    fn try_insert(&mut self, key: K, value: V);
    fn contains_key(&self, key: &K) -> bool;
    fn get(&self, key: &K) -> Option<&V>;
    fn remove_entry(&mut self, key: &K) -> Option<(K, V)>;
}

trait SetOperations<K> {
    fn new() -> Self;
    fn try_insert(&mut self, key: K);
    fn get(&self, key: &K) -> Option<&K>;
    fn take(&mut self, key: &K) -> Option<K>;
}

impl<K: LayoutKey, V: LayoutValue> MapOperations<K, V>
    for AllocxMap<K, V, BTreeMap<K, V, SystemAllocator>>
{
    fn new() -> Self {
        Self {
            inner: BTreeMap::new_in(SystemAllocator::new()),
            marker: PhantomData,
        }
    }

    fn try_insert(&mut self, key: K, value: V) {
        self.inner
            .try_insert(key, value)
            .expect("B-tree layout insertion");
    }

    fn contains_key(&self, key: &K) -> bool {
        self.inner.get(key).is_some()
    }

    fn get(&self, key: &K) -> Option<&V> {
        self.inner.get(key)
    }

    fn remove_entry(&mut self, key: &K) -> Option<(K, V)> {
        self.inner.remove_entry(key)
    }
}

impl<K: LayoutKey, V: LayoutValue> MapOperations<K, V>
    for AllocxMap<K, V, BPlusTreeMap<K, V, SystemAllocator>>
{
    fn new() -> Self {
        Self {
            inner: BPlusTreeMap::new_in(SystemAllocator::new()),
            marker: PhantomData,
        }
    }

    fn try_insert(&mut self, key: K, value: V) {
        self.inner
            .try_insert(key, value)
            .expect("B+ tree layout insertion");
    }

    fn contains_key(&self, key: &K) -> bool {
        self.inner.contains_key(key)
    }

    fn get(&self, key: &K) -> Option<&V> {
        self.inner.get(key)
    }

    fn remove_entry(&mut self, key: &K) -> Option<(K, V)> {
        self.inner.remove_entry(key)
    }
}

impl<K: LayoutKey> SetOperations<K> for AllocxSet<K, BTreeSet<K, SystemAllocator>> {
    fn new() -> Self {
        Self {
            inner: BTreeSet::new_in(SystemAllocator::new()),
            marker: PhantomData,
        }
    }

    fn try_insert(&mut self, key: K) {
        self.inner
            .try_insert(key)
            .expect("B-tree set layout insertion");
    }

    fn get(&self, key: &K) -> Option<&K> {
        self.inner.get(key)
    }

    fn take(&mut self, key: &K) -> Option<K> {
        self.inner.take(key)
    }
}

impl<K: LayoutKey> SetOperations<K> for AllocxSet<K, BPlusTreeSet<K, SystemAllocator>> {
    fn new() -> Self {
        Self {
            inner: BPlusTreeSet::new_in(SystemAllocator::new()),
            marker: PhantomData,
        }
    }

    fn try_insert(&mut self, key: K) {
        self.inner
            .try_insert(key)
            .expect("B+ tree set layout insertion");
    }

    fn get(&self, key: &K) -> Option<&K> {
        self.inner.get(key)
    }

    fn take(&mut self, key: &K) -> Option<K> {
        self.inner.take(key)
    }
}

impl LayoutKey for u32 {
    fn from_index(index: u32) -> Self {
        index.checked_mul(2).expect("B+ layout key index overflow")
    }

    fn from_miss_index(index: u32) -> Self {
        index
            .checked_mul(2)
            .and_then(|value| value.checked_add(1))
            .expect("B+ layout miss key index overflow")
    }
}

impl LayoutKey for WideKey {
    fn from_index(index: u32) -> Self {
        Self::from_index(index)
    }

    fn from_miss_index(index: u32) -> Self {
        Self::from_miss_index(index)
    }
}

impl LayoutValue for u32 {
    fn from_index(index: u32) -> Self {
        index.wrapping_mul(17)
    }

    fn observe(&self) -> u64 {
        u64::from(black_box(*self))
    }
}

impl LayoutValue for WideValue {
    fn from_index(index: u32) -> Self {
        Self::from_index(index)
    }

    fn observe(&self) -> u64 {
        self.observe()
    }
}

impl Suite {
    pub(super) fn run(harness: &Harness, plan: &WorkloadPlan, implementation: TreeImplementation) {
        println!(
            "meta,tree_layout_workload,hit query patterns=sequential evenly spaced across all entries;random fixed-seed sample;skewed-hot 90% from first 1% and 10% uniform; misses are interleaved gaps; query count=min(entries,{QUERY_ITEMS}); mutation batch=min(entries,{MUTATION_ITEMS})"
        );
        Self::run_map::<u32, u32>(harness, plan.layout_map_items(4, 4), implementation);
        Self::run_map::<u32, WideValue>(harness, plan.layout_map_items(4, 32), implementation);
        Self::run_map::<WideKey, u32>(harness, plan.layout_map_items(32, 4), implementation);
        Self::run_map::<WideKey, WideValue>(harness, plan.layout_map_items(32, 32), implementation);
        Self::run_set::<u32>(harness, plan.layout_set_items(4), implementation);
        Self::run_set::<WideKey>(harness, plan.layout_set_items(32), implementation);
    }

    fn run_map<K, V>(harness: &Harness, size: usize, implementation: TreeImplementation)
    where
        K: LayoutKey,
        V: LayoutValue,
    {
        match implementation {
            TreeImplementation::Btree => Self::run_map_with::<
                K,
                V,
                AllocxMap<K, V, BTreeMap<K, V, SystemAllocator>>,
            >(harness, size, implementation),
            TreeImplementation::Bplus => Self::run_map_with::<
                K,
                V,
                AllocxMap<K, V, BPlusTreeMap<K, V, SystemAllocator>>,
            >(harness, size, implementation),
        }
    }

    fn run_map_with<K, V, M>(harness: &Harness, size: usize, implementation: TreeImplementation)
    where
        K: LayoutKey,
        V: LayoutValue,
        M: MapOperations<K, V>,
    {
        let input = build_map_input::<K, V>(size, harness.seed());
        let label = format!(
            "{}/layout/map/key-{}-bytes/value-{}-bytes/working-set/{size}",
            implementation.name(),
            size_of::<K>(),
            size_of::<V>()
        );
        let standard_profile_label = format!("{label}/build-profile/std");
        let (mut standard, standard_stats) = harness.profile(&standard_profile_label, || {
            input.entries.iter().copied().collect::<StdMap<K, V>>()
        });
        println!(
            "layout-structure,{label},entries={size},implementation=std,allocation_calls={},live_requested_bytes={}",
            standard_stats.calls(),
            standard_stats.live_requested_bytes()
        );
        let allocx_profile_label = format!("{label}/build-profile/{}", implementation.name());
        let (mut allocx, allocation_stats) = harness.profile(&allocx_profile_label, || {
            let mut map = M::new();
            for (key, value) in &input.entries {
                map.try_insert(*key, *value);
            }
            map
        });
        println!(
            "layout-structure,{label},entries={size},implementation={},allocation_calls={},live_requested_bytes={}",
            implementation.name(),
            allocation_stats.calls(),
            allocation_stats.live_requested_bytes()
        );

        for (query_order, queries) in &input.hit_queries {
            for operation in ["contains-key", "get", "get-value"] {
                let name = format!("{label}/lookup-hit/{query_order}/{operation}");
                harness.run_pair(
                    &name,
                    || timed_map_query_std(&standard, queries, operation),
                    || timed_map_query_allocx(&allocx, queries, operation),
                );
            }
        }

        for operation in ["contains-key", "get"] {
            let name = format!("{label}/lookup-miss/random/{operation}");
            harness.run_pair(
                &name,
                || timed_map_query_std(&standard, &input.misses, operation),
                || timed_map_query_allocx(&allocx, &input.misses, operation),
            );
        }

        let name = format!("{label}/insert/random");
        harness.run_pair(
            &name,
            || {
                let start = Instant::now();
                for (key, value) in &input.insertions {
                    black_box(standard.insert(*key, *value));
                }
                let elapsed = start.elapsed().as_nanos();
                for (key, _) in &input.insertions {
                    black_box(standard.remove_entry(key));
                }
                elapsed
            },
            || {
                let start = Instant::now();
                for (key, value) in &input.insertions {
                    allocx.try_insert(*key, *value);
                }
                let elapsed = start.elapsed().as_nanos();
                for (key, _) in &input.insertions {
                    black_box(allocx.remove_entry(key));
                }
                elapsed
            },
        );

        let name = format!("{label}/remove/random");
        harness.run_pair(
            &name,
            || {
                let start = Instant::now();
                for (key, _) in &input.removals {
                    black_box(standard.remove_entry(key));
                }
                let elapsed = start.elapsed().as_nanos();
                for (key, value) in &input.removals {
                    standard.insert(*key, *value);
                }
                elapsed
            },
            || {
                let start = Instant::now();
                for (key, _) in &input.removals {
                    black_box(allocx.remove_entry(key));
                }
                let elapsed = start.elapsed().as_nanos();
                for (key, value) in &input.removals {
                    allocx.try_insert(*key, *value);
                }
                elapsed
            },
        );

        let name = format!("{label}/update/random");
        harness.run_pair(
            &name,
            || {
                let start = Instant::now();
                for (key, _) in &input.update_removals {
                    black_box(standard.remove_entry(key));
                }
                for (key, value) in &input.update_insertions {
                    black_box(standard.insert(*key, *value));
                }
                let elapsed = start.elapsed().as_nanos();
                for (key, _) in &input.update_insertions {
                    black_box(standard.remove_entry(key));
                }
                for (key, value) in &input.update_removals {
                    standard.insert(*key, *value);
                }
                elapsed
            },
            || {
                let start = Instant::now();
                for (key, _) in &input.update_removals {
                    black_box(allocx.remove_entry(key));
                }
                for (key, value) in &input.update_insertions {
                    allocx.try_insert(*key, *value);
                }
                let elapsed = start.elapsed().as_nanos();
                for (key, _) in &input.update_insertions {
                    black_box(allocx.remove_entry(key));
                }
                for (key, value) in &input.update_removals {
                    allocx.try_insert(*key, *value);
                }
                elapsed
            },
        );
    }

    fn run_set<K>(harness: &Harness, size: usize, implementation: TreeImplementation)
    where
        K: LayoutKey,
    {
        match implementation {
            TreeImplementation::Btree => Self::run_set_with::<
                K,
                AllocxSet<K, BTreeSet<K, SystemAllocator>>,
            >(harness, size, implementation),
            TreeImplementation::Bplus => Self::run_set_with::<
                K,
                AllocxSet<K, BPlusTreeSet<K, SystemAllocator>>,
            >(harness, size, implementation),
        }
    }

    fn run_set_with<K, M>(harness: &Harness, size: usize, implementation: TreeImplementation)
    where
        K: LayoutKey,
        M: SetOperations<K>,
    {
        let input = build_set_input::<K>(size, harness.seed());
        let label = format!(
            "{}/layout/set/key-{}-bytes/working-set/{size}",
            implementation.name(),
            size_of::<K>()
        );
        let standard_profile_label = format!("{label}/build-profile/std");
        let (mut standard, standard_stats) = harness.profile(&standard_profile_label, || {
            input.entries.iter().copied().collect::<StdSet<K>>()
        });
        println!(
            "layout-structure,{label},entries={size},implementation=std,allocation_calls={},live_requested_bytes={}",
            standard_stats.calls(),
            standard_stats.live_requested_bytes()
        );
        let allocx_profile_label = format!("{label}/build-profile/{}", implementation.name());
        let (mut allocx, allocation_stats) = harness.profile(&allocx_profile_label, || {
            let mut set = M::new();
            for key in &input.entries {
                set.try_insert(*key);
            }
            set
        });
        println!(
            "layout-structure,{label},entries={size},implementation={},allocation_calls={},live_requested_bytes={}",
            implementation.name(),
            allocation_stats.calls(),
            allocation_stats.live_requested_bytes()
        );

        for (query_order, queries) in &input.hit_queries {
            let name = format!("{label}/lookup-hit/{query_order}");
            harness.run_pair(
                &name,
                || timed_set_lookup_std(&standard, queries),
                || timed_set_lookup_allocx(&allocx, queries),
            );
        }

        let name = format!("{label}/lookup-miss/random");
        harness.run_pair(
            &name,
            || timed_set_lookup_std(&standard, &input.misses),
            || timed_set_lookup_allocx(&allocx, &input.misses),
        );

        let name = format!("{label}/insert/random");
        harness.run_pair(
            &name,
            || {
                let start = Instant::now();
                for key in &input.insertions {
                    black_box(standard.insert(*key));
                }
                let elapsed = start.elapsed().as_nanos();
                for key in &input.insertions {
                    black_box(standard.take(key));
                }
                elapsed
            },
            || {
                let start = Instant::now();
                for key in &input.insertions {
                    allocx.try_insert(*key);
                }
                let elapsed = start.elapsed().as_nanos();
                for key in &input.insertions {
                    black_box(allocx.take(key));
                }
                elapsed
            },
        );

        let name = format!("{label}/remove/random");
        harness.run_pair(
            &name,
            || {
                let start = Instant::now();
                for key in &input.removals {
                    black_box(standard.take(key));
                }
                let elapsed = start.elapsed().as_nanos();
                for key in &input.removals {
                    standard.insert(*key);
                }
                elapsed
            },
            || {
                let start = Instant::now();
                for key in &input.removals {
                    black_box(allocx.take(key));
                }
                let elapsed = start.elapsed().as_nanos();
                for key in &input.removals {
                    allocx.try_insert(*key);
                }
                elapsed
            },
        );

        let name = format!("{label}/update/random");
        harness.run_pair(
            &name,
            || {
                let start = Instant::now();
                for key in &input.update_removals {
                    black_box(standard.take(key));
                }
                for key in &input.update_insertions {
                    black_box(standard.insert(*key));
                }
                let elapsed = start.elapsed().as_nanos();
                for key in &input.update_insertions {
                    black_box(standard.take(key));
                }
                for key in &input.update_removals {
                    standard.insert(*key);
                }
                elapsed
            },
            || {
                let start = Instant::now();
                for key in &input.update_removals {
                    black_box(allocx.take(key));
                }
                for key in &input.update_insertions {
                    allocx.try_insert(*key);
                }
                let elapsed = start.elapsed().as_nanos();
                for key in &input.update_insertions {
                    black_box(allocx.take(key));
                }
                for key in &input.update_removals {
                    allocx.try_insert(*key);
                }
                elapsed
            },
        );
    }
}

fn build_map_input<K, V>(size: usize, seed: u64) -> MapInput<K, V>
where
    K: LayoutKey,
    V: LayoutValue,
{
    let size_u32 = u32::try_from(size).expect("B+ layout size must fit u32");
    let batch = size.min(MUTATION_ITEMS);
    let query_count = size.min(QUERY_ITEMS);
    assert!(size_u32 <= (u32::MAX - (MUTATION_ITEMS * 4) as u32) / 2);
    let entries = (0..size_u32)
        .map(|index| (K::from_index(index), V::from_index(index)))
        .collect();
    let hit_queries = hit_query_indices(size, query_count, seed)
        .into_iter()
        .map(|(label, indices)| {
            (
                label,
                indices
                    .into_iter()
                    .map(|index| K::from_index(index as u32))
                    .collect(),
            )
        })
        .collect();
    let misses = unique_random_indices(size, query_count, seed ^ 0x4d49_5353)
        .into_iter()
        .map(|index| K::from_miss_index(index as u32))
        .collect();
    let insertion_order = unique_random_indices(batch, batch, seed ^ 0x494e_5345);
    let insertions = insertion_order
        .into_iter()
        .map(|index| {
            let key = size_u32 + index as u32;
            (K::from_index(key), V::from_index(key))
        })
        .collect();
    let removal_order = unique_random_indices(size, batch, seed ^ 0x5245_4d4f);
    let removals = removal_order
        .into_iter()
        .map(|index| {
            let key = index as u32;
            (K::from_index(key), V::from_index(key))
        })
        .collect();
    let update_removal_order = unique_random_indices(size, batch, seed ^ 0x5550_4452);
    let update_removals = update_removal_order
        .into_iter()
        .map(|index| {
            let key = index as u32;
            (K::from_index(key), V::from_index(key))
        })
        .collect();
    let update_insert_order = unique_random_indices(batch, batch, seed ^ 0x5550_4449);
    let update_insertions = update_insert_order
        .into_iter()
        .map(|index| {
            let key = size_u32 + MUTATION_ITEMS as u32 + index as u32;
            (K::from_index(key), V::from_index(key))
        })
        .collect();
    MapInput {
        entries,
        hit_queries,
        misses,
        insertions,
        removals,
        update_removals,
        update_insertions,
    }
}

fn build_set_input<K>(size: usize, seed: u64) -> SetInput<K>
where
    K: LayoutKey,
{
    let size_u32 = u32::try_from(size).expect("B+ layout set size must fit u32");
    let batch = size.min(MUTATION_ITEMS);
    let query_count = size.min(QUERY_ITEMS);
    assert!(size_u32 <= (u32::MAX - (MUTATION_ITEMS * 4) as u32) / 2);
    let entries = (0..size_u32).map(K::from_index).collect();
    let hit_queries = hit_query_indices(size, query_count, seed)
        .into_iter()
        .map(|(label, indices)| {
            (
                label,
                indices
                    .into_iter()
                    .map(|index| K::from_index(index as u32))
                    .collect(),
            )
        })
        .collect();
    let misses = unique_random_indices(size, query_count, seed ^ 0x4d49_5353)
        .into_iter()
        .map(|index| K::from_miss_index(index as u32))
        .collect();
    let insertions = unique_random_indices(batch, batch, seed ^ 0x494e_5345)
        .into_iter()
        .map(|index| K::from_index(size_u32 + index as u32))
        .collect();
    let removals = unique_random_indices(size, batch, seed ^ 0x5245_4d4f)
        .into_iter()
        .map(|index| K::from_index(index as u32))
        .collect();
    let update_removals = unique_random_indices(size, batch, seed ^ 0x5550_4452)
        .into_iter()
        .map(|index| K::from_index(index as u32))
        .collect();
    let update_insertions = unique_random_indices(batch, batch, seed ^ 0x5550_4449)
        .into_iter()
        .map(|index| K::from_index(size_u32 + MUTATION_ITEMS as u32 + index as u32))
        .collect();
    SetInput {
        entries,
        hit_queries,
        misses,
        insertions,
        removals,
        update_removals,
        update_insertions,
    }
}

fn unique_random_indices(population: usize, count: usize, seed: u64) -> Vec<usize> {
    let mut swaps = HashMap::with_capacity(count.saturating_mul(2));
    let mut state = seed;
    let mut result = Vec::with_capacity(count);
    for index in 0..count {
        let remaining = population - index;
        let selected = index + next_random(&mut state) as usize % remaining;
        let selected_value = swaps.remove(&selected).unwrap_or(selected);
        let current_value = swaps.remove(&index).unwrap_or(index);
        if selected != index {
            swaps.insert(selected, current_value);
        }
        result.push(selected_value);
    }
    result
}

fn hit_query_indices(
    population: usize,
    count: usize,
    seed: u64,
) -> Vec<(&'static str, Vec<usize>)> {
    let sequential = (0..count)
        .map(|query| {
            if count == 1 {
                population / 2
            } else {
                (query as u64 * (population - 1) as u64 / (count - 1) as u64) as usize
            }
        })
        .collect();
    let random = unique_random_indices(population, count, seed ^ 0x4849_5452_414e_444f);
    let skewed_hot = skewed_indices(population, count, seed ^ 0x484f_5453_4b45_5745);
    vec![
        ("sequential", sequential),
        ("random", random),
        ("skewed-hot", skewed_hot),
    ]
}

fn skewed_indices(population: usize, count: usize, seed: u64) -> Vec<usize> {
    let hot_count = population.div_ceil(100).max(1);
    let mut state = seed;
    (0..count)
        .map(|_| {
            let selector = next_random(&mut state);
            if selector.is_multiple_of(10) {
                next_random(&mut state) as usize % population
            } else {
                next_random(&mut state) as usize % hot_count
            }
        })
        .collect()
}

fn next_random(state: &mut u64) -> u64 {
    if *state == 0 {
        *state = 0x9e37_79b9_7f4a_7c15;
    }
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn timed_map_query_std<K, V>(map: &StdMap<K, V>, queries: &[K], operation: &str) -> u128
where
    K: LayoutKey,
    V: LayoutValue,
{
    let start = Instant::now();
    match operation {
        "contains-key" => {
            for key in queries {
                black_box(map.contains_key(key));
            }
        }
        "get" => {
            for key in queries {
                black_box(map.get(key));
            }
        }
        "get-value" => {
            for key in queries {
                black_box(map.get(key).map(LayoutValue::observe));
            }
        }
        _ => panic!("unknown tree map lookup operation: {operation}"),
    }
    start.elapsed().as_nanos()
}

fn timed_map_query_allocx<K, V>(
    map: &impl MapOperations<K, V>,
    queries: &[K],
    operation: &str,
) -> u128
where
    K: LayoutKey,
    V: LayoutValue,
{
    let start = Instant::now();
    match operation {
        "contains-key" => {
            for key in queries {
                black_box(map.contains_key(key));
            }
        }
        "get" => {
            for key in queries {
                black_box(map.get(key));
            }
        }
        "get-value" => {
            for key in queries {
                black_box(map.get(key).map(LayoutValue::observe));
            }
        }
        _ => panic!("unknown tree map lookup operation: {operation}"),
    }
    start.elapsed().as_nanos()
}

fn timed_set_lookup_std<K>(set: &StdSet<K>, queries: &[K]) -> u128
where
    K: Ord,
{
    let start = Instant::now();
    for key in queries {
        black_box(set.get(key));
    }
    start.elapsed().as_nanos()
}

fn timed_set_lookup_allocx<K: LayoutKey>(set: &impl SetOperations<K>, queries: &[K]) -> u128 {
    let start = Instant::now();
    for key in queries {
        black_box(set.get(key));
    }
    start.elapsed().as_nanos()
}
