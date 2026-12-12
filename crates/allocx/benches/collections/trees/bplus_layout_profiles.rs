use std::{
    collections::{BTreeMap as StdMap, HashMap},
    fmt::Debug,
    hint::black_box,
    io::{self, BufRead, Write},
    process::id,
};

#[cfg(feature = "benchmark-diagnostics")]
use std::{
    cmp::Ordering,
    collections::BTreeSet as StdSet,
    mem::size_of,
    sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
};

#[cfg(feature = "benchmark-diagnostics")]
use allocx::bplus::{BPlusDiagnostics, BPlusDiagnosticsSnapshot, BPlusTreeSet, BPlusTreeStructure};

use allocx::bplus::BPlusTreeMap;
use allocx::core::Release;

use crate::common::{Harness, SystemAllocator};

const QUERY_ITEMS: usize = 4_096;
const COUNTER_REPETITIONS: usize = 16;

#[cfg(feature = "benchmark-diagnostics")]
static KEY_COMPARISONS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct WideKey([u64; 4]);

type WideValue = [u64; 4];

struct LookupQueries<K> {
    hit_queries: Vec<(&'static str, Vec<K>)>,
    misses: Vec<K>,
}

struct MapProfileInput<K, V> {
    entries: Vec<(K, V)>,
    queries: LookupQueries<K>,
}

#[cfg(feature = "benchmark-diagnostics")]
struct SetProfileInput<K> {
    entries: Vec<K>,
    queries: LookupQueries<K>,
}

#[cfg(feature = "benchmark-diagnostics")]
#[derive(Clone, Copy, Debug)]
#[repr(transparent)]
struct DiagnosticKey<K>(K);

#[cfg(feature = "benchmark-diagnostics")]
struct DiagnosticTreeMetrics {
    comparisons: usize,
    counters: BPlusDiagnosticsSnapshot,
    structure: BPlusTreeStructure,
}

#[cfg(feature = "benchmark-diagnostics")]
struct DiagnosticRecord<'a> {
    label: &'a str,
    implementation: &'a str,
    phase: &'a str,
    comparisons: usize,
    diagnostic_comparisons: usize,
    node_allocations: usize,
    node_request_bytes: usize,
    shape: Option<(&'a BPlusTreeStructure, &'a BPlusDiagnosticsSnapshot)>,
}

trait LayoutKey: Copy + Debug + Ord {
    fn from_index(index: u32) -> Self;
    fn from_miss_index(index: u32) -> Self;
}

trait LayoutValue: Copy + Debug {
    fn from_index(index: u32) -> Self;
    fn observe(&self) -> u64;
}

pub(crate) struct Suite;

#[cfg(feature = "benchmark-diagnostics")]
impl<K: PartialEq> PartialEq for DiagnosticKey<K> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

#[cfg(feature = "benchmark-diagnostics")]
impl<K: Eq> Eq for DiagnosticKey<K> {}

#[cfg(feature = "benchmark-diagnostics")]
impl<K: Ord> PartialOrd for DiagnosticKey<K> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(feature = "benchmark-diagnostics")]
impl<K: Ord> Ord for DiagnosticKey<K> {
    fn cmp(&self, other: &Self) -> Ordering {
        KEY_COMPARISONS.fetch_add(1, AtomicOrdering::Relaxed);
        self.0.cmp(&other.0)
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
        let value = u64::from(index) * 2;
        Self([value, value ^ 0x55, value ^ 0xaa, value])
    }

    fn from_miss_index(index: u32) -> Self {
        let value = u64::from(index) * 2 + 1;
        Self([value, value ^ 0x55, value ^ 0xaa, value])
    }
}

#[cfg(feature = "benchmark-diagnostics")]
impl<K: LayoutKey> LayoutKey for DiagnosticKey<K> {
    fn from_index(index: u32) -> Self {
        Self(K::from_index(index))
    }

    fn from_miss_index(index: u32) -> Self {
        Self(K::from_miss_index(index))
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
        let value = u64::from(index);
        [value, value.wrapping_mul(3), value.wrapping_mul(5), value]
    }

    fn observe(&self) -> u64 {
        black_box(self[0]) ^ black_box(self[1]) ^ black_box(self[2]) ^ black_box(self[3])
    }
}

impl Suite {
    pub(crate) fn profile(harness: &Harness) {
        #[cfg(feature = "benchmark-diagnostics")]
        {
            for (dataset, size) in [
                ("small", 64),
                ("cache", harness.cache_items()),
                ("large", harness.large_items()),
            ] {
                Self::profile_map::<u32, u32>(harness, dataset, size);
                Self::profile_map::<u32, WideValue>(harness, dataset, size);
                Self::profile_map::<WideKey, u32>(harness, dataset, size);
                Self::profile_map::<WideKey, WideValue>(harness, dataset, size);
                Self::profile_set::<u32>(harness, dataset, size);
                Self::profile_set::<WideKey>(harness, dataset, size);
            }
        }
        #[cfg(not(feature = "benchmark-diagnostics"))]
        {
            let _ = harness;
            panic!("bplus-layout-profile requires benchmark-diagnostics");
        }
    }

    pub(crate) fn counters(harness: &Harness, case: &str) {
        let size = match case.rsplit_once('/') {
            Some((prefix, "cache")) if prefix.starts_with("map/") => harness.cache_items(),
            Some((prefix, "large")) if prefix.starts_with("map/") => harness.large_items(),
            _ => panic!("invalid B+ lookup counter case: {case}"),
        };
        match case {
            "map/key-4-bytes/value-4-bytes/cache" | "map/key-4-bytes/value-4-bytes/large" => {
                Self::counter_map::<u32, u32>(harness, case, size)
            }
            "map/key-4-bytes/value-32-bytes/cache" | "map/key-4-bytes/value-32-bytes/large" => {
                Self::counter_map::<u32, WideValue>(harness, case, size)
            }
            "map/key-32-bytes/value-4-bytes/cache" | "map/key-32-bytes/value-4-bytes/large" => {
                Self::counter_map::<WideKey, u32>(harness, case, size)
            }
            "map/key-32-bytes/value-32-bytes/cache" | "map/key-32-bytes/value-32-bytes/large" => {
                Self::counter_map::<WideKey, WideValue>(harness, case, size)
            }
            _ => panic!("unsupported B+ lookup counter case: {case}"),
        }
    }

    fn counter_map<K, V>(harness: &Harness, case: &str, size: usize)
    where
        K: LayoutKey,
        V: LayoutValue,
    {
        let input = build_map_profile_input::<K, V>(size, harness.seed());
        let standard = input.entries.iter().copied().collect::<StdMap<K, V>>();
        let mut bplus = BPlusTreeMap::new_in(SystemAllocator::new());
        for (key, value) in &input.entries {
            bplus
                .try_insert(*key, *value)
                .expect("counter profile insert");
        }
        let label = format!("bplus-layout/{case}/{size}");
        println!("counter-server,ready,pid={},case={label}", id());
        io::stdout().flush().expect("flush counter server ready");

        for line in io::stdin().lock().lines() {
            let request = line.expect("read counter profile request");
            if request == "quit" {
                break;
            }
            let mut fields = request.splitn(3, ',');
            let implementation = fields.next().unwrap_or_default();
            let phase = fields.next().unwrap_or_default();
            let operation = fields.next().unwrap_or_default();
            let queries = profile_queries(&input.queries, phase)
                .unwrap_or_else(|| panic!("invalid counter profile phase: {phase}"));
            let checksum = match implementation {
                "std" => run_counter_query_std(&standard, queries, operation),
                "bplus" => run_counter_query_bplus(&bplus, queries, operation),
                _ => panic!("invalid counter profile implementation: {implementation}"),
            };
            println!(
                "counter-server,result,{label}/{phase}/{operation}/{implementation},query_count={},checksum={checksum}",
                queries.len() * COUNTER_REPETITIONS
            );
            io::stdout().flush().expect("flush counter profile result");
        }
    }

    #[cfg(feature = "benchmark-diagnostics")]
    fn profile_map<K, V>(harness: &Harness, dataset: &str, size: usize)
    where
        K: LayoutKey,
        V: LayoutValue,
    {
        let input = build_map_profile_input::<DiagnosticKey<K>, V>(size, harness.seed());
        let label = format!(
            "bplus-layout/map/key-{}-bytes/value-{}-bytes/{dataset}/{size}",
            size_of::<K>(),
            size_of::<V>()
        );
        let std_name = format!("profile/{label}/std-insert");
        let ((standard, std_comparisons), std_stats) = harness.profile(&std_name, || {
            KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
            let map = input.entries.iter().copied().collect::<StdMap<_, _>>();
            (map, KEY_COMPARISONS.load(AtomicOrdering::Relaxed))
        });
        println!(
            "layout-diagnostics,{label},implementation=std,phase=insert,comparisons={std_comparisons},node_allocations={},node_request_bytes={}",
            std_stats.calls(),
            std_stats.requested_bytes()
        );

        let bplus_name = format!("profile/{label}/bplus-insert");
        let ((bplus, bplus_metrics), bplus_stats) = harness.profile(&bplus_name, || {
            BPlusDiagnostics::reset();
            KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
            let mut map = BPlusTreeMap::new_in(SystemAllocator::new());
            for (key, value) in &input.entries {
                map.try_insert(*key, *value)
                    .expect("diagnostics B+ map profile insert");
            }
            let metrics = DiagnosticTreeMetrics {
                comparisons: KEY_COMPARISONS.load(AtomicOrdering::Relaxed),
                counters: BPlusDiagnostics::snapshot(),
                structure: map.diagnostic_structure(),
            };
            (map, metrics)
        });
        print_layout_diagnostics(DiagnosticRecord {
            label: &label,
            implementation: "bplus",
            phase: "insert",
            comparisons: bplus_metrics.comparisons,
            diagnostic_comparisons: bplus_metrics.counters.comparisons,
            node_allocations: bplus_metrics.counters.node_allocations,
            node_request_bytes: bplus_stats.requested_bytes(),
            shape: Some((&bplus_metrics.structure, &bplus_metrics.counters)),
        });

        for (phase, queries) in &input.queries.hit_queries {
            Self::profile_map_query(
                &label,
                &format!("lookup-hit/{phase}"),
                queries,
                &standard,
                &bplus,
            );
        }
        Self::profile_map_query(
            &label,
            "lookup-miss/random",
            &input.queries.misses,
            &standard,
            &bplus,
        );
    }

    #[cfg(feature = "benchmark-diagnostics")]
    fn profile_map_query<K, V>(
        label: &str,
        query_order: &str,
        queries: &[DiagnosticKey<K>],
        standard: &StdMap<DiagnosticKey<K>, V>,
        bplus: &BPlusTreeMap<DiagnosticKey<K>, V, SystemAllocator>,
    ) where
        K: LayoutKey,
        V: LayoutValue,
    {
        KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
        for key in queries {
            black_box(standard.get(key));
        }
        let standard_comparisons = KEY_COMPARISONS.load(AtomicOrdering::Relaxed);
        BPlusDiagnostics::reset();
        KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
        for key in queries {
            black_box(bplus.get(key));
        }
        let comparisons = KEY_COMPARISONS.load(AtomicOrdering::Relaxed);
        let diagnostic_comparisons = BPlusDiagnostics::snapshot().comparisons;
        println!(
            "layout-diagnostics,{label},implementation=std,phase={query_order},comparisons={standard_comparisons}"
        );
        println!(
            "layout-diagnostics,{label},implementation=bplus,phase={query_order},comparisons={comparisons},diagnostic_comparisons={diagnostic_comparisons},query_count={}",
            queries.len()
        );
    }

    #[cfg(feature = "benchmark-diagnostics")]
    fn profile_set<K>(harness: &Harness, dataset: &str, size: usize)
    where
        K: LayoutKey,
    {
        let input = build_set_profile_input::<DiagnosticKey<K>>(size, harness.seed());
        let label = format!(
            "bplus-layout/set/key-{}-bytes/{dataset}/{size}",
            size_of::<K>()
        );
        let std_name = format!("profile/{label}/std-insert");
        let ((standard, std_comparisons), std_stats) = harness.profile(&std_name, || {
            KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
            let set = input.entries.iter().copied().collect::<StdSet<_>>();
            (set, KEY_COMPARISONS.load(AtomicOrdering::Relaxed))
        });
        println!(
            "layout-diagnostics,{label},implementation=std,phase=insert,comparisons={std_comparisons},node_allocations={},node_request_bytes={}",
            std_stats.calls(),
            std_stats.requested_bytes()
        );

        let bplus_name = format!("profile/{label}/bplus-insert");
        let ((bplus, bplus_metrics), bplus_stats) = harness.profile(&bplus_name, || {
            BPlusDiagnostics::reset();
            KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
            let mut set = BPlusTreeSet::new_in(SystemAllocator::new());
            for key in &input.entries {
                set.try_insert(*key)
                    .expect("diagnostics B+ set profile insert");
            }
            let metrics = DiagnosticTreeMetrics {
                comparisons: KEY_COMPARISONS.load(AtomicOrdering::Relaxed),
                counters: BPlusDiagnostics::snapshot(),
                structure: set.diagnostic_structure(),
            };
            (set, metrics)
        });
        print_layout_diagnostics(DiagnosticRecord {
            label: &label,
            implementation: "bplus",
            phase: "insert",
            comparisons: bplus_metrics.comparisons,
            diagnostic_comparisons: bplus_metrics.counters.comparisons,
            node_allocations: bplus_metrics.counters.node_allocations,
            node_request_bytes: bplus_stats.requested_bytes(),
            shape: Some((&bplus_metrics.structure, &bplus_metrics.counters)),
        });

        for (phase, queries) in &input.queries.hit_queries {
            KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
            for key in queries {
                black_box(standard.get(key));
            }
            let standard_comparisons = KEY_COMPARISONS.load(AtomicOrdering::Relaxed);
            BPlusDiagnostics::reset();
            KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
            for key in queries {
                black_box(bplus.get(key));
            }
            println!(
                "layout-diagnostics,{label},implementation=std,phase=lookup-hit/{phase},comparisons={standard_comparisons}"
            );
            println!(
                "layout-diagnostics,{label},implementation=bplus,phase=lookup-hit/{phase},comparisons={},diagnostic_comparisons={},query_count={},entry_count={}",
                KEY_COMPARISONS.load(AtomicOrdering::Relaxed),
                BPlusDiagnostics::snapshot().comparisons,
                queries.len(),
                input.entries.len()
            );
        }
        BPlusDiagnostics::reset();
        KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
        for key in &input.queries.misses {
            black_box(standard.get(key));
        }
        let standard_comparisons = KEY_COMPARISONS.load(AtomicOrdering::Relaxed);
        BPlusDiagnostics::reset();
        KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
        for key in &input.queries.misses {
            black_box(bplus.get(key));
        }
        println!(
            "layout-diagnostics,{label},implementation=std,phase=lookup-miss/random,comparisons={standard_comparisons}"
        );
        println!(
            "layout-diagnostics,{label},implementation=bplus,phase=lookup-miss/random,comparisons={},diagnostic_comparisons={},query_count={},entry_count={}",
            KEY_COMPARISONS.load(AtomicOrdering::Relaxed),
            BPlusDiagnostics::snapshot().comparisons,
            input.queries.misses.len(),
            input.entries.len()
        );
    }
}

#[cfg(feature = "benchmark-diagnostics")]
fn print_layout_diagnostics(record: DiagnosticRecord<'_>) {
    if let Some((structure, counters)) = record.shape {
        println!(
            "layout-diagnostics,{},implementation={},phase={},comparisons={},diagnostic_comparisons={},node_allocations={},node_request_bytes={},entries={},height={},node_count={},leaf_count={},internal_count={},leaf_min_entries={},leaf_max_entries={},leaf_avg_entries={:.2},leaf_occupancy_pct={:.2},internal_min_children={},internal_max_children={},internal_child_count={},internal_child_capacity={},internal_occupancy_pct={:.2},leaf_splits={},internal_splits={}",
            record.label,
            record.implementation,
            record.phase,
            record.comparisons,
            record.diagnostic_comparisons,
            record.node_allocations,
            record.node_request_bytes,
            structure.entries,
            structure.height,
            structure.node_count,
            structure.leaf_count,
            structure.internal_count,
            structure.min_leaf_entries,
            structure.max_leaf_entries,
            structure.entries as f64 / structure.leaf_count.max(1) as f64,
            structure.entries as f64 / structure.leaf_capacity.max(1) as f64 * 100.0,
            structure.min_internal_children,
            structure.max_internal_children,
            structure.internal_child_count,
            structure.internal_child_capacity,
            structure.internal_child_count as f64 / structure.internal_child_capacity.max(1) as f64
                * 100.0,
            counters.leaf_splits,
            counters.internal_splits
        );
    } else {
        println!(
            "layout-diagnostics,{},implementation={},phase={},comparisons={},diagnostic_comparisons={},node_allocations={},node_request_bytes={}",
            record.label,
            record.implementation,
            record.phase,
            record.comparisons,
            record.diagnostic_comparisons,
            record.node_allocations,
            record.node_request_bytes
        );
    }
}

fn build_map_profile_input<K, V>(size: usize, seed: u64) -> MapProfileInput<K, V>
where
    K: LayoutKey,
    V: LayoutValue,
{
    let size_u32 = u32::try_from(size).expect("B+ layout size must fit u32");
    let entries = (0..size_u32)
        .map(|index| (K::from_index(index), V::from_index(index)))
        .collect();
    MapProfileInput {
        entries,
        queries: build_lookup_queries(size, seed),
    }
}

#[cfg(feature = "benchmark-diagnostics")]
fn build_set_profile_input<K>(size: usize, seed: u64) -> SetProfileInput<K>
where
    K: LayoutKey,
{
    let size_u32 = u32::try_from(size).expect("B+ layout set size must fit u32");
    SetProfileInput {
        entries: (0..size_u32).map(K::from_index).collect(),
        queries: build_lookup_queries(size, seed),
    }
}

fn build_lookup_queries<K: LayoutKey>(size: usize, seed: u64) -> LookupQueries<K> {
    assert!(size <= u32::MAX as usize / 2 + 1);
    let query_count = size.min(QUERY_ITEMS);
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
    LookupQueries {
        hit_queries,
        misses,
    }
}

fn profile_queries<'a, K>(queries: &'a LookupQueries<K>, phase: &str) -> Option<&'a [K]> {
    if phase == "lookup-miss/random" {
        return Some(&queries.misses);
    }
    let pattern = phase.strip_prefix("lookup-hit/")?;
    queries
        .hit_queries
        .iter()
        .find(|(label, _)| *label == pattern)
        .map(|(_, values)| values.as_slice())
}

fn run_counter_query_std<K, V>(map: &StdMap<K, V>, queries: &[K], operation: &str) -> u64
where
    K: Ord,
    V: LayoutValue,
{
    let mut checksum = 0_u64;
    match operation {
        "contains-key" => {
            for _ in 0..COUNTER_REPETITIONS {
                for key in queries {
                    checksum = checksum.wrapping_add(u64::from(black_box(map.contains_key(key))));
                }
            }
        }
        "get" => {
            for _ in 0..COUNTER_REPETITIONS {
                for key in queries {
                    black_box(map.get(key));
                }
            }
        }
        "get-value" => {
            for _ in 0..COUNTER_REPETITIONS {
                for key in queries {
                    checksum =
                        checksum.rotate_left(7) ^ map.get(key).map_or(0, LayoutValue::observe);
                }
            }
        }
        _ => panic!("unknown B+ map counter operation: {operation}"),
    }
    black_box(checksum)
}

fn run_counter_query_bplus<K, V, A>(
    map: &BPlusTreeMap<K, V, A>,
    queries: &[K],
    operation: &str,
) -> u64
where
    K: Ord,
    V: LayoutValue,
    A: Release,
{
    let mut checksum = 0_u64;
    match operation {
        "contains-key" => {
            for _ in 0..COUNTER_REPETITIONS {
                for key in queries {
                    checksum = checksum.wrapping_add(u64::from(black_box(map.contains_key(key))));
                }
            }
        }
        "get" => {
            for _ in 0..COUNTER_REPETITIONS {
                for key in queries {
                    black_box(map.get(key));
                }
            }
        }
        "get-value" => {
            for _ in 0..COUNTER_REPETITIONS {
                for key in queries {
                    checksum =
                        checksum.rotate_left(7) ^ map.get(key).map_or(0, LayoutValue::observe);
                }
            }
        }
        _ => panic!("unknown B+ map counter operation: {operation}"),
    }
    black_box(checksum)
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
