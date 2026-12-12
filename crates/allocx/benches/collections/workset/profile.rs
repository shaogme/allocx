use std::{
    collections::{BTreeMap as StdMap, BTreeSet as StdSet},
    fmt::Debug,
};

use allocx::{
    bplus::{BPlusTreeMap, BPlusTreeSet},
    btree::{BTreeMap, BTreeSet},
};

use crate::{
    common::{Harness, SystemAllocator},
    options::{MAX_BENCH_ITEMS, TreeImplementation},
    workset::types::{CostlyKey, WideKey, WideValue, WorkloadFamily, WorkloadProfile},
};

pub(super) struct WorkloadProfiler;

impl WorkloadProfiler {
    pub(super) fn measure_all(
        harness: &Harness,
        sizes: &[(WorkloadFamily, usize)],
        implementation: TreeImplementation,
    ) -> Result<Vec<WorkloadProfile>, String> {
        Self::validate_sizes(sizes)?;
        sizes
            .iter()
            .map(|(family, items)| Self::measure_family(harness, *family, *items, implementation))
            .collect()
    }

    fn measure_family(
        harness: &Harness,
        family: WorkloadFamily,
        items: usize,
        implementation: TreeImplementation,
    ) -> Result<WorkloadProfile, String> {
        let (standard, bplus) = match family {
            WorkloadFamily::StandardMap | WorkloadFamily::LayoutMap4By4 => {
                profile_map::<u32, u32, _, _>(
                    harness,
                    family,
                    items,
                    implementation,
                    |index| index,
                    |index| index,
                )
            }
            WorkloadFamily::StandardSet | WorkloadFamily::LayoutSet4 => {
                profile_set::<u32, _>(harness, family, items, implementation, |index| index)
            }
            WorkloadFamily::CostlyOrdMap => profile_map::<CostlyKey, WideValue, _, _>(
                harness,
                family,
                items,
                implementation,
                CostlyKey::from_index,
                wide_value_from_index,
            ),
            WorkloadFamily::LayoutMap4By32 => profile_map::<u32, WideValue, _, _>(
                harness,
                family,
                items,
                implementation,
                |index| index,
                wide_value_from_index,
            ),
            WorkloadFamily::LayoutMap32By4 => profile_map::<WideKey, u32, _, _>(
                harness,
                family,
                items,
                implementation,
                WideKey::from_index,
                |index| index,
            ),
            WorkloadFamily::LayoutMap32By32 => profile_map::<WideKey, WideValue, _, _>(
                harness,
                family,
                items,
                implementation,
                WideKey::from_index,
                wide_value_from_index,
            ),
            WorkloadFamily::LayoutSet32 => profile_set::<WideKey, _>(
                harness,
                family,
                items,
                implementation,
                WideKey::from_index,
            ),
        };
        Ok(WorkloadProfile::new(family, items, standard, bplus))
    }

    pub(super) fn validate_sizes(sizes: &[(WorkloadFamily, usize)]) -> Result<(), String> {
        let distinct: StdSet<_> = sizes.iter().map(|(family, _)| family).collect();
        if sizes.len() != WorkloadFamily::ALL.len() || distinct.len() != WorkloadFamily::ALL.len() {
            return Err("workload plan must define each family exactly once".into());
        }
        for (_, items) in sizes {
            if *items == 0 || *items > MAX_BENCH_ITEMS {
                return Err(format!("items must be between 1 and {MAX_BENCH_ITEMS}"));
            }
        }
        Ok(())
    }
}

fn profile_map<K, V, FK, FV>(
    harness: &Harness,
    family: WorkloadFamily,
    items: usize,
    implementation: TreeImplementation,
    make_key: FK,
    make_value: FV,
) -> (usize, usize)
where
    K: Debug + Ord,
    FK: Fn(u32) -> K + Copy,
    FV: Fn(u32) -> V + Copy,
    V: Debug,
{
    let std_label = format!("workset/{}/std", family.name());
    let (standard, standard_stats) = harness.profile(&std_label, || {
        (0..items as u32)
            .map(|index| (make_key(index), make_value(index)))
            .collect::<StdMap<K, V>>()
    });
    drop(standard);
    let allocx_label = format!("workset/{}/{}", family.name(), implementation.name());
    let allocx_stats = match implementation {
        TreeImplementation::Btree => {
            let (map, stats) = harness.profile(&allocx_label, || {
                let mut map = BTreeMap::new_in(SystemAllocator::new());
                for index in 0..items as u32 {
                    map.try_insert(make_key(index), make_value(index))
                        .expect("workset BTreeMap profile insertion");
                }
                map
            });
            drop(map);
            stats
        }
        TreeImplementation::Bplus => {
            let (map, stats) = harness.profile(&allocx_label, || {
                let mut map = BPlusTreeMap::new_in(SystemAllocator::new());
                for index in 0..items as u32 {
                    map.try_insert(make_key(index), make_value(index))
                        .expect("workset BPlusTreeMap profile insertion");
                }
                map
            });
            drop(map);
            stats
        }
    };
    (
        standard_stats.live_requested_bytes(),
        allocx_stats.live_requested_bytes(),
    )
}

fn profile_set<K, F>(
    harness: &Harness,
    family: WorkloadFamily,
    items: usize,
    implementation: TreeImplementation,
    make_key: F,
) -> (usize, usize)
where
    K: Debug + Ord,
    F: Fn(u32) -> K + Copy,
{
    let std_label = format!("workset/{}/std", family.name());
    let (standard, standard_stats) = harness.profile(&std_label, || {
        (0..items as u32).map(make_key).collect::<StdSet<K>>()
    });
    drop(standard);
    let allocx_label = format!("workset/{}/{}", family.name(), implementation.name());
    let allocx_stats = match implementation {
        TreeImplementation::Btree => {
            let (set, stats) = harness.profile(&allocx_label, || {
                let mut set = BTreeSet::new_in(SystemAllocator::new());
                for index in 0..items as u32 {
                    set.try_insert(make_key(index))
                        .expect("workset BTreeSet profile insertion");
                }
                set
            });
            drop(set);
            stats
        }
        TreeImplementation::Bplus => {
            let (set, stats) = harness.profile(&allocx_label, || {
                let mut set = BPlusTreeSet::new_in(SystemAllocator::new());
                for index in 0..items as u32 {
                    set.try_insert(make_key(index))
                        .expect("workset BPlusTreeSet profile insertion");
                }
                set
            });
            drop(set);
            stats
        }
    };
    (
        standard_stats.live_requested_bytes(),
        allocx_stats.live_requested_bytes(),
    )
}

fn wide_value_from_index(index: u32) -> WideValue {
    WideValue::from_index(index)
}
