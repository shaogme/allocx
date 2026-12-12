use core::cmp::Ordering;
use std::{
    collections::{BTreeMap as StdMap, BTreeSet as StdSet},
    hint::black_box,
    mem::size_of,
    sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
    vec::Vec,
};

use allocx::btree::{BTreeMap as AllocxMap, BTreeSet as AllocxSet};

use crate::{
    common::{AllocationStats, Harness, SystemAllocator},
    statistics::Statistics,
};

#[cfg(feature = "benchmark-diagnostics")]
use allocx::{
    bplus::{
        BPlusDiagnostics, BPlusDiagnosticsSnapshot, BPlusTreeMap, BPlusTreeSet, BPlusTreeStructure,
    },
    btree::{BTreeDiagnostics, BTreeMutationCounts},
};

static COMPARISONS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug)]
struct ProfileKey(u32);

#[cfg(feature = "benchmark-diagnostics")]
#[derive(Clone, Copy)]
struct MutationMetrics {
    splits: usize,
    borrows: usize,
    merges: usize,
}

struct TreeMetrics {
    insert_comparisons: usize,
    hit_comparisons: usize,
    miss_comparisons: usize,
    remove_comparisons: usize,
    node_allocations: usize,
    node_request_bytes: usize,
    released_nodes: usize,
    remaining_blocks_after_remove: usize,
    entries: usize,
    #[cfg(feature = "benchmark-diagnostics")]
    insert_mutations: Option<MutationMetrics>,
    #[cfg(feature = "benchmark-diagnostics")]
    remove_mutations: Option<MutationMetrics>,
}

#[derive(Clone, Copy)]
struct TreeInput<'a> {
    label: &'a str,
    insertions: &'a [u32],
    hits: &'a [u32],
    misses: &'a [u32],
    removals: &'a [u32],
    order: &'a str,
}

struct TreeCounts {
    insert_comparisons: usize,
    hit_comparisons: usize,
    miss_comparisons: usize,
    remove_comparisons: usize,
    inserted: AllocationStats,
    removed: AllocationStats,
    after_remove: AllocationStats,
    entries: usize,
    #[cfg(feature = "benchmark-diagnostics")]
    insert_mutations: Option<MutationMetrics>,
    #[cfg(feature = "benchmark-diagnostics")]
    remove_mutations: Option<MutationMetrics>,
}

#[cfg(feature = "benchmark-diagnostics")]
struct BPlusProfileMetrics {
    insert_comparisons: usize,
    hit_comparisons: usize,
    miss_comparisons: usize,
    remove_comparisons: usize,
    insert_counts: BPlusDiagnosticsSnapshot,
    hit_counts: BPlusDiagnosticsSnapshot,
    miss_counts: BPlusDiagnosticsSnapshot,
    remove_counts: BPlusDiagnosticsSnapshot,
    inserted: AllocationStats,
    removed: AllocationStats,
    after_remove: AllocationStats,
    structure: BPlusTreeStructure,
}

pub(crate) struct Suite;

impl Suite {
    pub(crate) fn run(harness: &Harness) {
        let sizes = [64, harness.cache_items(), harness.large_items()];
        for size in sizes {
            let ascending: Vec<u32> = (0..size as u32).collect();
            let mut reverse = ascending.clone();
            reverse.reverse();
            let random = shuffled(&ascending, harness.seed());
            let misses: Vec<u32> = (size as u32..size.saturating_mul(2) as u32).collect();
            let insertion_orders = [
                ("ascending", &ascending),
                ("reverse", &reverse),
                ("random", &random),
            ];
            let deletion_orders = [("sequential", &ascending), ("random", &random)];
            for (insertion_label, insertions) in insertion_orders {
                for (deletion_label, removal) in deletion_orders {
                    let map_label = format!("btree-map/{insertion_label}/items-{size}");
                    let input = TreeInput {
                        label: &map_label,
                        insertions,
                        hits: &ascending,
                        misses: &misses,
                        removals: removal,
                        order: deletion_label,
                    };
                    Self::profile_std_map(harness, input);
                    Self::profile_allocx_map(harness, input);
                    #[cfg(feature = "benchmark-diagnostics")]
                    Self::profile_allocx_bplus_map(harness, input);
                    let set_label = format!("btree-set/{insertion_label}/items-{size}");
                    let input = TreeInput {
                        label: &set_label,
                        ..input
                    };
                    Self::profile_std_set(harness, input);
                    Self::profile_allocx_set(harness, input);
                    #[cfg(feature = "benchmark-diagnostics")]
                    Self::profile_allocx_bplus_set(harness, input);
                }
            }
        }
    }

    fn profile_std_map(harness: &Harness, input: TreeInput<'_>) {
        let name = format!("profile/{}/{}/std", input.label, input.order);
        let (metrics, _) = harness.profile(&name, || {
            let mut map = StdMap::new();
            let before = Harness::allocation_snapshot();
            reset_comparisons();
            for key in input.insertions {
                map.insert(ProfileKey(*key), *key);
            }
            let insert_comparisons = comparison_count();
            let after_insert = Harness::allocation_snapshot();
            reset_comparisons();
            for key in input.hits {
                black_box(map.get(&ProfileKey(*key)));
            }
            let hit_comparisons = comparison_count();
            reset_comparisons();
            for key in input.misses {
                black_box(map.get(&ProfileKey(*key)));
            }
            let miss_comparisons = comparison_count();
            reset_comparisons();
            let before_remove = Harness::allocation_snapshot();
            for key in input.removals {
                black_box(map.remove_entry(&ProfileKey(*key)));
            }
            let remove_comparisons = comparison_count();
            let after_remove = Harness::allocation_snapshot();
            tree_metrics(TreeCounts {
                insert_comparisons,
                hit_comparisons,
                miss_comparisons,
                remove_comparisons,
                inserted: after_insert.difference(before),
                removed: after_remove.difference(before_remove),
                after_remove,
                entries: input.insertions.len(),
                #[cfg(feature = "benchmark-diagnostics")]
                insert_mutations: None,
                #[cfg(feature = "benchmark-diagnostics")]
                remove_mutations: None,
            })
        });
        print_tree_metrics(&name, &metrics);
    }

    fn profile_allocx_map(harness: &Harness, input: TreeInput<'_>) {
        let name = format!("profile/{}/{}/allocx", input.label, input.order);
        let (metrics, _) = harness.profile(&name, || {
            let mut map = AllocxMap::new_in(SystemAllocator::new());
            let before = Harness::allocation_snapshot();
            reset_comparisons();
            #[cfg(feature = "benchmark-diagnostics")]
            BTreeDiagnostics::reset();
            for key in input.insertions {
                map.try_insert(ProfileKey(*key), *key)
                    .expect("profile map insert");
            }
            let insert_comparisons = comparison_count();
            #[cfg(feature = "benchmark-diagnostics")]
            let insert_mutations = mutation_metrics(BTreeDiagnostics::snapshot());
            let after_insert = Harness::allocation_snapshot();
            reset_comparisons();
            for key in input.hits {
                black_box(map.get(&ProfileKey(*key)));
            }
            let hit_comparisons = comparison_count();
            reset_comparisons();
            for key in input.misses {
                black_box(map.get(&ProfileKey(*key)));
            }
            let miss_comparisons = comparison_count();
            reset_comparisons();
            #[cfg(feature = "benchmark-diagnostics")]
            BTreeDiagnostics::reset();
            let before_remove = Harness::allocation_snapshot();
            for key in input.removals {
                black_box(map.remove_entry(&ProfileKey(*key)));
            }
            let remove_comparisons = comparison_count();
            #[cfg(feature = "benchmark-diagnostics")]
            let remove_mutations = mutation_metrics(BTreeDiagnostics::snapshot());
            let after_remove = Harness::allocation_snapshot();
            tree_metrics(TreeCounts {
                insert_comparisons,
                hit_comparisons,
                miss_comparisons,
                remove_comparisons,
                inserted: after_insert.difference(before),
                removed: after_remove.difference(before_remove),
                after_remove,
                entries: input.insertions.len(),
                #[cfg(feature = "benchmark-diagnostics")]
                insert_mutations: Some(insert_mutations),
                #[cfg(feature = "benchmark-diagnostics")]
                remove_mutations: Some(remove_mutations),
            })
        });
        print_tree_metrics(&name, &metrics);
    }

    fn profile_std_set(harness: &Harness, input: TreeInput<'_>) {
        let name = format!("profile/{}/{}/std", input.label, input.order);
        let (metrics, _) = harness.profile(&name, || {
            let mut set = StdSet::new();
            let before = Harness::allocation_snapshot();
            reset_comparisons();
            for key in input.insertions {
                set.insert(ProfileKey(*key));
            }
            let insert_comparisons = comparison_count();
            let after_insert = Harness::allocation_snapshot();
            reset_comparisons();
            for key in input.hits {
                black_box(set.get(&ProfileKey(*key)));
            }
            let hit_comparisons = comparison_count();
            reset_comparisons();
            for key in input.misses {
                black_box(set.get(&ProfileKey(*key)));
            }
            let miss_comparisons = comparison_count();
            reset_comparisons();
            let before_remove = Harness::allocation_snapshot();
            for key in input.removals {
                black_box(set.take(&ProfileKey(*key)));
            }
            let remove_comparisons = comparison_count();
            let after_remove = Harness::allocation_snapshot();
            tree_metrics(TreeCounts {
                insert_comparisons,
                hit_comparisons,
                miss_comparisons,
                remove_comparisons,
                inserted: after_insert.difference(before),
                removed: after_remove.difference(before_remove),
                after_remove,
                entries: input.insertions.len(),
                #[cfg(feature = "benchmark-diagnostics")]
                insert_mutations: None,
                #[cfg(feature = "benchmark-diagnostics")]
                remove_mutations: None,
            })
        });
        print_tree_metrics(&name, &metrics);
    }

    fn profile_allocx_set(harness: &Harness, input: TreeInput<'_>) {
        let name = format!("profile/{}/{}/allocx", input.label, input.order);
        let (metrics, _) = harness.profile(&name, || {
            let mut set = AllocxSet::new_in(SystemAllocator::new());
            let before = Harness::allocation_snapshot();
            reset_comparisons();
            #[cfg(feature = "benchmark-diagnostics")]
            BTreeDiagnostics::reset();
            for key in input.insertions {
                set.try_insert(ProfileKey(*key))
                    .expect("profile set insert");
            }
            let insert_comparisons = comparison_count();
            #[cfg(feature = "benchmark-diagnostics")]
            let insert_mutations = mutation_metrics(BTreeDiagnostics::snapshot());
            let after_insert = Harness::allocation_snapshot();
            reset_comparisons();
            for key in input.hits {
                black_box(set.get(&ProfileKey(*key)));
            }
            let hit_comparisons = comparison_count();
            reset_comparisons();
            for key in input.misses {
                black_box(set.get(&ProfileKey(*key)));
            }
            let miss_comparisons = comparison_count();
            reset_comparisons();
            #[cfg(feature = "benchmark-diagnostics")]
            BTreeDiagnostics::reset();
            let before_remove = Harness::allocation_snapshot();
            for key in input.removals {
                black_box(set.take(&ProfileKey(*key)));
            }
            let remove_comparisons = comparison_count();
            #[cfg(feature = "benchmark-diagnostics")]
            let remove_mutations = mutation_metrics(BTreeDiagnostics::snapshot());
            let after_remove = Harness::allocation_snapshot();
            tree_metrics(TreeCounts {
                insert_comparisons,
                hit_comparisons,
                miss_comparisons,
                remove_comparisons,
                inserted: after_insert.difference(before),
                removed: after_remove.difference(before_remove),
                after_remove,
                entries: input.insertions.len(),
                #[cfg(feature = "benchmark-diagnostics")]
                insert_mutations: Some(insert_mutations),
                #[cfg(feature = "benchmark-diagnostics")]
                remove_mutations: Some(remove_mutations),
            })
        });
        print_tree_metrics(&name, &metrics);
    }

    #[cfg(feature = "benchmark-diagnostics")]
    fn profile_allocx_bplus_map(harness: &Harness, input: TreeInput<'_>) {
        let name = format!("profile/{}/{}/allocx-bplus", input.label, input.order);
        let (metrics, _) = harness.profile(&name, || {
            let mut map = BPlusTreeMap::new_in(SystemAllocator::new());
            let before = Harness::allocation_snapshot();
            BPlusDiagnostics::reset();
            reset_comparisons();
            for key in input.insertions {
                map.try_insert(ProfileKey(*key), *key)
                    .expect("profile B+ map insert");
            }
            let insert_comparisons = comparison_count();
            let insert_counts = BPlusDiagnostics::snapshot();
            let structure = map.diagnostic_structure();
            let after_insert = Harness::allocation_snapshot();
            BPlusDiagnostics::reset();
            reset_comparisons();
            for key in input.hits {
                black_box(map.get(&ProfileKey(*key)));
            }
            let hit_comparisons = comparison_count();
            let hit_counts = BPlusDiagnostics::snapshot();
            BPlusDiagnostics::reset();
            reset_comparisons();
            for key in input.misses {
                black_box(map.get(&ProfileKey(*key)));
            }
            let miss_comparisons = comparison_count();
            let miss_counts = BPlusDiagnostics::snapshot();
            BPlusDiagnostics::reset();
            reset_comparisons();
            let before_remove = Harness::allocation_snapshot();
            for key in input.removals {
                black_box(map.remove(&ProfileKey(*key)));
            }
            let remove_comparisons = comparison_count();
            let remove_counts = BPlusDiagnostics::snapshot();
            let after_remove = Harness::allocation_snapshot();
            BPlusProfileMetrics {
                insert_comparisons,
                hit_comparisons,
                miss_comparisons,
                remove_comparisons,
                insert_counts,
                hit_counts,
                miss_counts,
                remove_counts,
                inserted: after_insert.difference(before),
                removed: after_remove.difference(before_remove),
                after_remove,
                structure,
            }
        });
        print_bplus_profile(&name, &metrics);
    }

    #[cfg(feature = "benchmark-diagnostics")]
    fn profile_allocx_bplus_set(harness: &Harness, input: TreeInput<'_>) {
        let name = format!("profile/{}/{}/allocx-bplus", input.label, input.order);
        let (metrics, _) = harness.profile(&name, || {
            let mut set = BPlusTreeSet::new_in(SystemAllocator::new());
            let before = Harness::allocation_snapshot();
            BPlusDiagnostics::reset();
            reset_comparisons();
            for key in input.insertions {
                set.try_insert(ProfileKey(*key))
                    .expect("profile B+ set insert");
            }
            let insert_comparisons = comparison_count();
            let insert_counts = BPlusDiagnostics::snapshot();
            let structure = set.diagnostic_structure();
            let after_insert = Harness::allocation_snapshot();
            BPlusDiagnostics::reset();
            reset_comparisons();
            for key in input.hits {
                black_box(set.get(&ProfileKey(*key)));
            }
            let hit_comparisons = comparison_count();
            let hit_counts = BPlusDiagnostics::snapshot();
            BPlusDiagnostics::reset();
            reset_comparisons();
            for key in input.misses {
                black_box(set.get(&ProfileKey(*key)));
            }
            let miss_comparisons = comparison_count();
            let miss_counts = BPlusDiagnostics::snapshot();
            BPlusDiagnostics::reset();
            reset_comparisons();
            let before_remove = Harness::allocation_snapshot();
            for key in input.removals {
                black_box(set.take(&ProfileKey(*key)));
            }
            let remove_comparisons = comparison_count();
            let remove_counts = BPlusDiagnostics::snapshot();
            let after_remove = Harness::allocation_snapshot();
            BPlusProfileMetrics {
                insert_comparisons,
                hit_comparisons,
                miss_comparisons,
                remove_comparisons,
                insert_counts,
                hit_counts,
                miss_counts,
                remove_counts,
                inserted: after_insert.difference(before),
                removed: after_remove.difference(before_remove),
                after_remove,
                structure,
            }
        });
        print_bplus_profile(&name, &metrics);
    }
}

#[cfg(feature = "benchmark-diagnostics")]
fn print_bplus_profile(name: &str, metrics: &BPlusProfileMetrics) {
    let structure = &metrics.structure;
    let leaf_occupancy = structure.entries as f64 / structure.leaf_capacity.max(1) as f64 * 100.0;
    let internal_occupancy = structure.internal_child_count as f64
        / structure.internal_child_capacity.max(1) as f64
        * 100.0;
    println!(
        "profile-bplus,{name},key_bytes={},value_bytes={},entries={},height={},node_count={},leaf_count={},internal_count={},leaf_slot_capacity={},leaf_min_entries={},leaf_max_entries={},leaf_avg_entries={:.2},leaf_occupancy_pct={:.2},internal_child_capacity_per_node={},internal_min_children={},internal_max_children={},internal_occupancy_pct={:.2},internal_child_count={},insert_comparisons={},hit_comparisons={},miss_comparisons={},remove_comparisons={},diagnostic_insert_comparisons={},diagnostic_hit_comparisons={},diagnostic_miss_comparisons={},diagnostic_remove_comparisons={},node_allocations={},node_request_bytes={},node_releases={},insert_leaf_splits={},insert_internal_splits={},remove_borrows={},remove_merges={},remaining_blocks_after_remove={}",
        size_of::<ProfileKey>(),
        size_of::<u32>(),
        structure.entries,
        structure.height,
        structure.node_count,
        structure.leaf_count,
        structure.internal_count,
        structure.leaf_capacity / structure.leaf_count.max(1),
        structure.min_leaf_entries,
        structure.max_leaf_entries,
        structure.entries as f64 / structure.leaf_count.max(1) as f64,
        leaf_occupancy,
        structure.internal_child_capacity / structure.internal_count.max(1),
        structure.min_internal_children,
        structure.max_internal_children,
        internal_occupancy,
        structure.internal_child_count,
        metrics.insert_comparisons,
        metrics.hit_comparisons,
        metrics.miss_comparisons,
        metrics.remove_comparisons,
        metrics.insert_counts.comparisons,
        metrics.hit_counts.comparisons,
        metrics.miss_counts.comparisons,
        metrics.remove_counts.comparisons,
        metrics.inserted.calls(),
        metrics.inserted.requested_bytes(),
        metrics.removed.releases(),
        metrics.insert_counts.leaf_splits,
        metrics.insert_counts.internal_splits,
        metrics.remove_counts.borrows,
        metrics.remove_counts.merges,
        metrics.after_remove.live_blocks(),
    );
}

impl PartialEq for ProfileKey {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for ProfileKey {}

impl PartialOrd for ProfileKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ProfileKey {
    fn cmp(&self, other: &Self) -> Ordering {
        COMPARISONS.fetch_add(1, AtomicOrdering::Relaxed);
        self.0.cmp(&other.0)
    }
}

fn tree_metrics(counts: TreeCounts) -> TreeMetrics {
    let node_allocations = counts.inserted.calls();
    TreeMetrics {
        insert_comparisons: counts.insert_comparisons,
        hit_comparisons: counts.hit_comparisons,
        miss_comparisons: counts.miss_comparisons,
        remove_comparisons: counts.remove_comparisons,
        node_allocations,
        node_request_bytes: counts.inserted.requested_bytes(),
        released_nodes: counts.removed.releases(),
        remaining_blocks_after_remove: counts.after_remove.live_blocks(),
        entries: counts.entries,
        #[cfg(feature = "benchmark-diagnostics")]
        insert_mutations: counts.insert_mutations,
        #[cfg(feature = "benchmark-diagnostics")]
        remove_mutations: counts.remove_mutations,
    }
}

fn print_tree_metrics(name: &str, metrics: &TreeMetrics) {
    let occupancy = format!("{:.2}", metrics.node_occupancy_pct());
    let average_keys_per_node = format!("{:.2}", metrics.average_keys_per_node());
    #[cfg(feature = "benchmark-diagnostics")]
    let insert_splits = mutation_split_count(metrics.insert_mutations);
    #[cfg(not(feature = "benchmark-diagnostics"))]
    let insert_splits = "unavailable".to_owned();
    #[cfg(feature = "benchmark-diagnostics")]
    let insert_borrows = mutation_borrow_count(metrics.insert_mutations);
    #[cfg(not(feature = "benchmark-diagnostics"))]
    let insert_borrows = "unavailable".to_owned();
    #[cfg(feature = "benchmark-diagnostics")]
    let insert_merges = mutation_merge_count(metrics.insert_mutations);
    #[cfg(not(feature = "benchmark-diagnostics"))]
    let insert_merges = "unavailable".to_owned();
    #[cfg(feature = "benchmark-diagnostics")]
    let remove_splits = mutation_split_count(metrics.remove_mutations);
    #[cfg(not(feature = "benchmark-diagnostics"))]
    let remove_splits = "unavailable".to_owned();
    #[cfg(feature = "benchmark-diagnostics")]
    let remove_borrows = mutation_borrow_count(metrics.remove_mutations);
    #[cfg(not(feature = "benchmark-diagnostics"))]
    let remove_borrows = "unavailable".to_owned();
    #[cfg(feature = "benchmark-diagnostics")]
    let remove_merges = mutation_merge_count(metrics.remove_mutations);
    #[cfg(not(feature = "benchmark-diagnostics"))]
    let remove_merges = "unavailable".to_owned();
    println!(
        "profile-btree,{name},key_bytes={},value_bytes={},entries={},insert_comparisons={},hit_comparisons={},miss_comparisons={},remove_comparisons={},node_allocations={},node_request_bytes={},request_bytes_per_node={},average_keys_per_allocx_node={average_keys_per_node},estimated_allocx_node_occupancy_pct={occupancy},released_nodes={},remaining_blocks_after_remove={},insert_splits={},insert_borrows={},insert_merges={},remove_splits={},remove_borrows={},remove_merges={}",
        size_of::<ProfileKey>(),
        size_of::<u32>(),
        metrics.entries,
        metrics.insert_comparisons,
        metrics.hit_comparisons,
        metrics.miss_comparisons,
        metrics.remove_comparisons,
        metrics.node_allocations,
        metrics.node_request_bytes,
        metrics.node_request_bytes / metrics.node_allocations.max(1),
        metrics.released_nodes,
        metrics.remaining_blocks_after_remove,
        insert_splits,
        insert_borrows,
        insert_merges,
        remove_splits,
        remove_borrows,
        remove_merges
    );
}

impl TreeMetrics {
    fn average_keys_per_node(&self) -> f64 {
        self.entries as f64 / self.node_allocations.max(1) as f64
    }

    fn node_occupancy_pct(&self) -> f64 {
        self.average_keys_per_node() / 15.0 * 100.0
    }
}

#[cfg(feature = "benchmark-diagnostics")]
fn mutation_metrics(counts: BTreeMutationCounts) -> MutationMetrics {
    MutationMetrics {
        splits: counts.splits,
        borrows: counts.borrows,
        merges: counts.merges,
    }
}

#[cfg(feature = "benchmark-diagnostics")]
fn mutation_split_count(metrics: Option<MutationMetrics>) -> String {
    metrics
        .map(|metrics| metrics.splits.to_string())
        .unwrap_or_else(|| "unavailable".to_owned())
}

#[cfg(feature = "benchmark-diagnostics")]
fn mutation_borrow_count(metrics: Option<MutationMetrics>) -> String {
    metrics
        .map(|metrics| metrics.borrows.to_string())
        .unwrap_or_else(|| "unavailable".to_owned())
}

#[cfg(feature = "benchmark-diagnostics")]
fn mutation_merge_count(metrics: Option<MutationMetrics>) -> String {
    metrics
        .map(|metrics| metrics.merges.to_string())
        .unwrap_or_else(|| "unavailable".to_owned())
}

fn reset_comparisons() {
    COMPARISONS.store(0, AtomicOrdering::Relaxed);
}

fn comparison_count() -> usize {
    COMPARISONS.load(AtomicOrdering::Relaxed)
}

fn shuffled(values: &[u32], seed: u64) -> Vec<u32> {
    let mut result = values.to_vec();
    let mut state = seed;
    for index in (1..result.len()).rev() {
        let other = Statistics::next_random(&mut state) as usize % (index + 1);
        result.swap(index, other);
    }
    result
}
