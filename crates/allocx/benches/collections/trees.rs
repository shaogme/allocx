#[path = "trees_api.rs"]
mod api;
#[path = "trees/bplus_layout_profiles.rs"]
mod bplus_layout_profiles;
#[path = "trees/tree_layout.rs"]
mod tree_layout;
#[path = "trees/typed.rs"]
mod typed;

use std::{
    collections::{BTreeMap as StdMap, BTreeSet as StdSet},
    hint::black_box,
    time::Instant,
};

use allocx::{
    bplus::{BPlusTreeMap, BPlusTreeSet},
    btree::{BTreeMap as AllocxMap, BTreeSet as AllocxSet},
};

use crate::{
    common::{Harness, SystemAllocator},
    options::{BenchmarkPart, TreeImplementation},
    statistics::Statistics,
    workset::WorkloadPlan,
};

use self::typed::{RandomInputs, TreeOperations, TypedWorkloads};

struct InputSet {
    label: &'static str,
    keys: Vec<u32>,
    sequential_hits: Vec<u32>,
    misses: Vec<u32>,
    random_hits: Vec<u32>,
    skewed_hot_hits: Vec<u32>,
}

struct LookupWorkload<'a> {
    implementation: TreeImplementation,
    label: &'a str,
    collection: &'a str,
    outcome: &'a str,
    order: &'a str,
    items: usize,
    queries: usize,
}

const QUERY_ITEMS: usize = 4_096;

pub(crate) struct Suite;

impl Suite {
    pub(crate) fn run_btree(harness: &Harness, plan: &WorkloadPlan, part: BenchmarkPart) {
        Self::run(harness, TreeImplementation::Btree, plan, part);
    }

    pub(crate) fn run_bplus(harness: &Harness, plan: &WorkloadPlan, part: BenchmarkPart) {
        Self::run(harness, TreeImplementation::Bplus, plan, part);
    }

    pub(crate) fn run_bplus_layout_profile(harness: &Harness) {
        bplus_layout_profiles::Suite::profile(harness);
    }

    pub(crate) fn run_bplus_layout_counters(harness: &Harness, case: &str) {
        bplus_layout_profiles::Suite::counters(harness, case);
    }

    fn run(
        harness: &Harness,
        implementation: TreeImplementation,
        workset_plan: &WorkloadPlan,
        part: BenchmarkPart,
    ) {
        println!("meta,tree-implementation,{}", implementation.name());
        println!(
            "meta,tree_costly_ord,CostlyKey::cmp performs 32 deterministic mixing rounds before numeric ordering"
        );
        println!(
            "meta,tree_query_count,lookup uses min(entries, {QUERY_ITEMS}) queries; sequential queries are evenly spaced across the full key range"
        );
        if matches!(part, BenchmarkPart::Standard | BenchmarkPart::All) {
            println!("meta,group,standard");
            Self::run_standard_size(
                harness,
                "working-set",
                workset_plan.standard_items(),
                implementation,
            );
            TypedWorkloads::run_wide_key_value(
                harness,
                implementation,
                workset_plan.layout_map_items(32, 32),
            );
            TypedWorkloads::run_costly_ord(
                harness,
                implementation,
                workset_plan.costly_ord_items(),
            );
            api::Suite::run(harness, implementation, workset_plan.standard_items());
        }
        if matches!(part, BenchmarkPart::Layout | BenchmarkPart::All) {
            println!("meta,group,layout");
            tree_layout::Suite::run(harness, workset_plan, implementation);
        }
    }

    fn run_standard_size(
        harness: &Harness,
        label: &'static str,
        size: usize,
        implementation: TreeImplementation,
    ) {
        let input = InputSet::new(size, label, harness.seed());
        Self::run_insert(
            harness,
            &input,
            "ascending",
            input.ascending(),
            implementation,
        );
        Self::run_insert(harness, &input, "reverse", input.reversed(), implementation);
        Self::run_insert(
            harness,
            &input,
            "random",
            input.randomized(harness.seed()),
            implementation,
        );
        Self::run_lookup(harness, &input, implementation);
        Self::run_remove(
            harness,
            &input,
            "sequential",
            input.ascending(),
            implementation,
        );
        Self::run_remove(
            harness,
            &input,
            "random",
            input.randomized(harness.seed()),
            implementation,
        );
    }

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

    fn run_insert(
        harness: &Harness,
        input: &InputSet,
        order: &str,
        keys: Vec<u32>,
        implementation: TreeImplementation,
    ) {
        let name = format!(
            "{}/{}/insert/{order}/{}",
            implementation.name(),
            input.label,
            keys.len()
        );
        Self::run_pair(
            harness,
            &name,
            implementation,
            TreeOperations::new(
                || std_map_insert(&keys),
                || allocx_map_insert(&keys),
                || TypedWorkloads::bplus_map_insert(&keys),
            ),
        );
        let name = format!(
            "{}-set/{}/insert/{order}/{}",
            implementation.name(),
            input.label,
            keys.len()
        );
        Self::run_pair(
            harness,
            &name,
            implementation,
            TreeOperations::new(
                || std_set_insert(&keys),
                || allocx_set_insert(&keys),
                || TypedWorkloads::bplus_set_insert(&keys),
            ),
        );
    }

    fn run_lookup(harness: &Harness, input: &InputSet, implementation: TreeImplementation) {
        let hit_patterns = [
            ("sequential", input.sequential_hits.as_slice()),
            ("random", input.random_hits.as_slice()),
            ("skewed-hot", input.skewed_hot_hits.as_slice()),
        ];
        let standard_map: StdMap<u32, u32> = input.keys.iter().map(|key| (*key, *key)).collect();
        let standard_set: StdSet<u32> = input.keys.iter().copied().collect();

        match implementation {
            TreeImplementation::Btree => {
                let mut allocx_map = AllocxMap::new_in(SystemAllocator::new());
                let mut allocx_set = AllocxSet::new_in(SystemAllocator::new());
                for key in &input.keys {
                    allocx_map
                        .try_insert(*key, *key)
                        .expect("BTreeMap lookup setup");
                    allocx_set.try_insert(*key).expect("BTreeSet lookup setup");
                }
                for (query_order, queries) in hit_patterns {
                    let map_name = lookup_workload_name(LookupWorkload {
                        implementation,
                        label: input.label,
                        collection: "map",
                        outcome: "hit",
                        order: query_order,
                        items: input.keys.len(),
                        queries: queries.len(),
                    });
                    run_prepared_pair(
                        harness,
                        &map_name,
                        || std_map_lookup(&standard_map, queries),
                        || allocx_map_lookup(&allocx_map, queries),
                    );
                    let set_name = lookup_workload_name(LookupWorkload {
                        implementation,
                        label: input.label,
                        collection: "set",
                        outcome: "hit",
                        order: query_order,
                        items: input.keys.len(),
                        queries: queries.len(),
                    });
                    run_prepared_pair(
                        harness,
                        &set_name,
                        || std_set_lookup(&standard_set, queries),
                        || allocx_set_lookup(&allocx_set, queries),
                    );
                }
                let query_order = "sequential";
                let map_name = lookup_workload_name(LookupWorkload {
                    implementation,
                    label: input.label,
                    collection: "map",
                    outcome: "miss",
                    order: query_order,
                    items: input.keys.len(),
                    queries: input.misses.len(),
                });
                run_prepared_pair(
                    harness,
                    &map_name,
                    || std_map_lookup(&standard_map, &input.misses),
                    || allocx_map_lookup(&allocx_map, &input.misses),
                );
                let set_name = lookup_workload_name(LookupWorkload {
                    implementation,
                    label: input.label,
                    collection: "set",
                    outcome: "miss",
                    order: query_order,
                    items: input.keys.len(),
                    queries: input.misses.len(),
                });
                run_prepared_pair(
                    harness,
                    &set_name,
                    || std_set_lookup(&standard_set, &input.misses),
                    || allocx_set_lookup(&allocx_set, &input.misses),
                );
            }
            TreeImplementation::Bplus => {
                let mut allocx_map = BPlusTreeMap::new_in(SystemAllocator::new());
                let mut allocx_set = BPlusTreeSet::new_in(SystemAllocator::new());
                for key in &input.keys {
                    allocx_map
                        .try_insert(*key, *key)
                        .expect("B+ tree map lookup setup");
                    allocx_set
                        .try_insert(*key)
                        .expect("B+ tree set lookup setup");
                }
                for (query_order, queries) in hit_patterns {
                    let map_name = lookup_workload_name(LookupWorkload {
                        implementation,
                        label: input.label,
                        collection: "map",
                        outcome: "hit",
                        order: query_order,
                        items: input.keys.len(),
                        queries: queries.len(),
                    });
                    run_prepared_pair(
                        harness,
                        &map_name,
                        || std_map_lookup(&standard_map, queries),
                        || TypedWorkloads::bplus_map_lookup(&allocx_map, queries),
                    );
                    let set_name = lookup_workload_name(LookupWorkload {
                        implementation,
                        label: input.label,
                        collection: "set",
                        outcome: "hit",
                        order: query_order,
                        items: input.keys.len(),
                        queries: queries.len(),
                    });
                    run_prepared_pair(
                        harness,
                        &set_name,
                        || std_set_lookup(&standard_set, queries),
                        || TypedWorkloads::bplus_set_lookup(&allocx_set, queries),
                    );
                }
                let query_order = "sequential";
                let map_name = lookup_workload_name(LookupWorkload {
                    implementation,
                    label: input.label,
                    collection: "map",
                    outcome: "miss",
                    order: query_order,
                    items: input.keys.len(),
                    queries: input.misses.len(),
                });
                run_prepared_pair(
                    harness,
                    &map_name,
                    || std_map_lookup(&standard_map, &input.misses),
                    || TypedWorkloads::bplus_map_lookup(&allocx_map, &input.misses),
                );
                let set_name = lookup_workload_name(LookupWorkload {
                    implementation,
                    label: input.label,
                    collection: "set",
                    outcome: "miss",
                    order: query_order,
                    items: input.keys.len(),
                    queries: input.misses.len(),
                });
                run_prepared_pair(
                    harness,
                    &set_name,
                    || std_set_lookup(&standard_set, &input.misses),
                    || TypedWorkloads::bplus_set_lookup(&allocx_set, &input.misses),
                );
            }
        }
    }

    fn run_remove(
        harness: &Harness,
        input: &InputSet,
        order: &str,
        keys: Vec<u32>,
        implementation: TreeImplementation,
    ) {
        let name = format!(
            "{}/{}/remove-{order}/{}",
            implementation.name(),
            input.label,
            keys.len()
        );
        Self::run_pair(
            harness,
            &name,
            implementation,
            TreeOperations::new(
                || std_map_remove(&input.keys, &keys),
                || allocx_map_remove(&input.keys, &keys),
                || TypedWorkloads::bplus_map_remove(&input.keys, &keys),
            ),
        );
        let name = format!(
            "{}-set/{}/remove-{order}/{}",
            implementation.name(),
            input.label,
            keys.len()
        );
        Self::run_pair(
            harness,
            &name,
            implementation,
            TreeOperations::new(
                || std_set_remove(&input.keys, &keys),
                || allocx_set_remove(&input.keys, &keys),
                || TypedWorkloads::bplus_set_remove(&input.keys, &keys),
            ),
        );
    }
}

impl InputSet {
    fn new(size: usize, label: &'static str, seed: u64) -> Self {
        let keys: Vec<u32> = (0..size as u32).map(|index| index * 2).collect();
        let query_indices = evenly_spaced_indices(size, QUERY_ITEMS.min(size));
        let sequential_hits: Vec<u32> = query_indices.iter().map(|index| keys[*index]).collect();
        let misses: Vec<u32> = query_indices
            .iter()
            .map(|index| *index as u32 * 2 + 1)
            .collect();
        let random_hits =
            RandomInputs::shuffled_values(&sequential_hits, seed ^ 0x4849_5452_4541_4e44);
        let skewed_hot_hits =
            RandomInputs::skewed_values(&keys, query_indices.len(), seed ^ 0x484f_5453_4b45_5745);
        Self {
            label,
            keys,
            sequential_hits,
            misses,
            random_hits,
            skewed_hot_hits,
        }
    }

    fn ascending(&self) -> Vec<u32> {
        self.keys.clone()
    }

    fn reversed(&self) -> Vec<u32> {
        let mut keys = self.keys.clone();
        keys.reverse();
        keys
    }

    fn randomized(&self, seed: u64) -> Vec<u32> {
        let mut keys = self.keys.clone();
        let mut state = seed;
        for index in (1..keys.len()).rev() {
            let other = Statistics::next_random(&mut state) as usize % (index + 1);
            keys.swap(index, other);
        }
        keys
    }
}

fn std_map_insert(keys: &[u32]) -> u128 {
    let mut map = StdMap::new();
    let start = Instant::now();
    for key in keys {
        map.insert(*key, key.wrapping_mul(17));
    }
    black_box(&map);
    start.elapsed().as_nanos()
}

fn allocx_map_insert(keys: &[u32]) -> u128 {
    let mut map = AllocxMap::new_in(SystemAllocator::new());
    let start = Instant::now();
    for key in keys {
        map.try_insert(*key, key.wrapping_mul(17))
            .expect("BTreeMap insert");
    }
    black_box(&map);
    start.elapsed().as_nanos()
}

fn std_set_insert(keys: &[u32]) -> u128 {
    let mut set = StdSet::new();
    let start = Instant::now();
    for key in keys {
        set.insert(*key);
    }
    black_box(&set);
    start.elapsed().as_nanos()
}

fn allocx_set_insert(keys: &[u32]) -> u128 {
    let mut set = AllocxSet::new_in(SystemAllocator::new());
    let start = Instant::now();
    for key in keys {
        set.try_insert(*key).expect("BTreeSet insert");
    }
    black_box(&set);
    start.elapsed().as_nanos()
}

fn lookup_workload_name(workload: LookupWorkload<'_>) -> String {
    let prefix = match workload.collection {
        "map" => format!("{}/{}", workload.implementation.name(), workload.label),
        _ => format!("{}-set/{}", workload.implementation.name(), workload.label),
    };
    format!(
        "{prefix}/lookup-{}/{}/items-{}/queries-{}",
        workload.outcome, workload.order, workload.items, workload.queries
    )
}

fn evenly_spaced_indices(items: usize, count: usize) -> Vec<usize> {
    if count == 0 {
        return Vec::new();
    }
    (0..count)
        .map(|index| index.saturating_mul(items) / count)
        .collect()
}

fn run_prepared_pair<F, G>(harness: &Harness, workload: &str, std: F, allocx: G)
where
    F: FnMut() -> u128,
    G: FnMut() -> u128,
{
    harness.run_pair(workload, std, allocx);
}

fn std_map_lookup(map: &StdMap<u32, u32>, queries: &[u32]) -> u128 {
    let start = Instant::now();
    for key in queries {
        black_box(map.get(key));
    }
    start.elapsed().as_nanos()
}

fn allocx_map_lookup(map: &AllocxMap<u32, u32, SystemAllocator>, queries: &[u32]) -> u128 {
    let start = Instant::now();
    for key in queries {
        black_box(map.get(key));
    }
    start.elapsed().as_nanos()
}

fn std_set_lookup(set: &StdSet<u32>, queries: &[u32]) -> u128 {
    let start = Instant::now();
    for key in queries {
        black_box(set.get(key));
    }
    start.elapsed().as_nanos()
}

fn allocx_set_lookup(set: &AllocxSet<u32, SystemAllocator>, queries: &[u32]) -> u128 {
    let start = Instant::now();
    for key in queries {
        black_box(set.get(key));
    }
    start.elapsed().as_nanos()
}

fn std_map_remove(contents: &[u32], removals: &[u32]) -> u128 {
    let mut map = StdMap::new();
    for key in contents {
        map.insert(*key, *key);
    }
    let start = Instant::now();
    for key in removals {
        black_box(map.remove_entry(key));
    }
    black_box(map.len());
    start.elapsed().as_nanos()
}

fn allocx_map_remove(contents: &[u32], removals: &[u32]) -> u128 {
    let mut map = AllocxMap::new_in(SystemAllocator::new());
    for key in contents {
        map.try_insert(*key, *key).expect("BTreeMap setup");
    }
    let start = Instant::now();
    for key in removals {
        black_box(map.remove_entry(key));
    }
    black_box(map.len());
    start.elapsed().as_nanos()
}

fn std_set_remove(contents: &[u32], removals: &[u32]) -> u128 {
    let mut set: StdSet<u32> = contents.iter().copied().collect();
    let start = Instant::now();
    for key in removals {
        black_box(set.take(key));
    }
    black_box(set.len());
    start.elapsed().as_nanos()
}

fn allocx_set_remove(contents: &[u32], removals: &[u32]) -> u128 {
    let mut set = AllocxSet::new_in(SystemAllocator::new());
    for key in contents {
        set.try_insert(*key).expect("BTreeSet setup");
    }
    let start = Instant::now();
    for key in removals {
        black_box(set.take(key));
    }
    black_box(set.len());
    start.elapsed().as_nanos()
}
