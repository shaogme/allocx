#[path = "trees_api/range.rs"]
mod range;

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
    options::TreeImplementation,
};

use self::range::RangeOps;

pub(crate) struct Suite;

type Operation = fn(&[u32]) -> u128;

struct ApiCase {
    name: &'static str,
    standard: Operation,
    btree: Operation,
    bplus: Operation,
}

impl Suite {
    pub(crate) fn run(harness: &Harness, implementation: TreeImplementation, items: usize) {
        let keys: Vec<u32> = (0..items as u32).collect();
        let entries = keys.len();
        let implementation_name = implementation.name();

        let map_operations = [
            ApiCase {
                name: "map/get-mut",
                standard: timed_std_get_mut,
                btree: timed_btree_get_mut,
                bplus: timed_bplus_get_mut,
            },
            ApiCase {
                name: "map/pop-first",
                standard: timed_std_pop_first,
                btree: timed_btree_pop_first,
                bplus: timed_bplus_pop_first,
            },
            ApiCase {
                name: "map/pop-last",
                standard: timed_std_pop_last,
                btree: timed_btree_pop_last,
                bplus: timed_bplus_pop_last,
            },
            ApiCase {
                name: "map/clone",
                standard: timed_std_clone,
                btree: timed_btree_clone,
                bplus: timed_bplus_clone,
            },
            ApiCase {
                name: "map/clear",
                standard: timed_std_clear,
                btree: timed_btree_clear,
                bplus: timed_bplus_clear,
            },
            ApiCase {
                name: "map/range-hit",
                standard: RangeOps::timed_std_range_hit,
                btree: RangeOps::timed_btree_range_hit,
                bplus: RangeOps::timed_bplus_range_hit,
            },
            ApiCase {
                name: "map/range-nth",
                standard: RangeOps::timed_std_range_nth,
                btree: RangeOps::timed_btree_range_nth,
                bplus: RangeOps::timed_bplus_range_nth,
            },
            ApiCase {
                name: "map/range-nth-back",
                standard: RangeOps::timed_std_range_nth_back,
                btree: RangeOps::timed_btree_range_nth_back,
                bplus: RangeOps::timed_bplus_range_nth_back,
            },
            ApiCase {
                name: "map/range-miss",
                standard: RangeOps::timed_std_range_miss,
                btree: RangeOps::timed_btree_range_miss,
                bplus: RangeOps::timed_bplus_range_miss,
            },
            ApiCase {
                name: "map/iterate",
                standard: timed_std_iterate,
                btree: timed_btree_iterate,
                bplus: timed_bplus_iterate,
            },
            ApiCase {
                name: "map/iterate-nth",
                standard: timed_std_nth,
                btree: timed_btree_nth,
                bplus: timed_bplus_nth,
            },
            ApiCase {
                name: "map/iterate-nth-back",
                standard: timed_std_nth_back,
                btree: timed_btree_nth_back,
                bplus: timed_bplus_nth_back,
            },
            ApiCase {
                name: "map/iterate-interleaved-ends",
                standard: timed_std_interleaved_ends,
                btree: timed_btree_interleaved_ends,
                bplus: timed_bplus_interleaved_ends,
            },
        ];
        for case in map_operations {
            let workload = format!("{implementation_name}-api/{}/{entries}", case.name);
            Self::run_case(harness, &workload, case, &keys, implementation);
        }

        let set_operations = [
            ApiCase {
                name: "set/pop-first",
                standard: timed_std_set_pop_first,
                btree: timed_btree_set_pop_first,
                bplus: timed_bplus_set_pop_first,
            },
            ApiCase {
                name: "set/pop-last",
                standard: timed_std_set_pop_last,
                btree: timed_btree_set_pop_last,
                bplus: timed_bplus_set_pop_last,
            },
            ApiCase {
                name: "set/range-hit",
                standard: RangeOps::timed_std_set_range_hit,
                btree: RangeOps::timed_btree_set_range_hit,
                bplus: RangeOps::timed_bplus_set_range_hit,
            },
            ApiCase {
                name: "set/range-nth",
                standard: RangeOps::timed_std_set_range_nth,
                btree: RangeOps::timed_btree_set_range_nth,
                bplus: RangeOps::timed_bplus_set_range_nth,
            },
            ApiCase {
                name: "set/range-nth-back",
                standard: RangeOps::timed_std_set_range_nth_back,
                btree: RangeOps::timed_btree_set_range_nth_back,
                bplus: RangeOps::timed_bplus_set_range_nth_back,
            },
            ApiCase {
                name: "set/range-miss",
                standard: RangeOps::timed_std_set_range_miss,
                btree: RangeOps::timed_btree_set_range_miss,
                bplus: RangeOps::timed_bplus_set_range_miss,
            },
            ApiCase {
                name: "set/iterate",
                standard: timed_std_set_iterate,
                btree: timed_btree_set_iterate,
                bplus: timed_bplus_set_iterate,
            },
            ApiCase {
                name: "set/iterate-nth",
                standard: timed_std_set_nth,
                btree: timed_btree_set_nth,
                bplus: timed_bplus_set_nth,
            },
            ApiCase {
                name: "set/iterate-nth-back",
                standard: timed_std_set_nth_back,
                btree: timed_btree_set_nth_back,
                bplus: timed_bplus_set_nth_back,
            },
            ApiCase {
                name: "set/iterate-interleaved-ends",
                standard: timed_std_set_interleaved_ends,
                btree: timed_btree_set_interleaved_ends,
                bplus: timed_bplus_set_interleaved_ends,
            },
        ];
        for case in set_operations {
            let workload = format!("{implementation_name}-api/{}/{entries}", case.name);
            Self::run_case(harness, &workload, case, &keys, implementation);
        }
    }

    fn run_case(
        harness: &Harness,
        workload: &str,
        case: ApiCase,
        keys: &[u32],
        implementation: TreeImplementation,
    ) {
        let allocx = match implementation {
            TreeImplementation::Btree => case.btree,
            TreeImplementation::Bplus => case.bplus,
        };
        harness.run_pair(workload, || (case.standard)(keys), || allocx(keys));
    }
}

fn std_map(keys: &[u32]) -> StdMap<u32, u32> {
    keys.iter().copied().map(|key| (key, key)).collect()
}

fn btree_map(keys: &[u32]) -> AllocxMap<u32, u32, SystemAllocator> {
    let mut map = AllocxMap::new_in(SystemAllocator::new());
    for key in keys {
        map.try_insert(*key, *key).expect("BTreeMap setup");
    }
    map
}

fn bplus_map(keys: &[u32]) -> BPlusTreeMap<u32, u32, SystemAllocator> {
    let mut map = BPlusTreeMap::new_in(SystemAllocator::new());
    for key in keys {
        map.try_insert(*key, *key).expect("BPlusTreeMap setup");
    }
    map
}

fn std_set(keys: &[u32]) -> StdSet<u32> {
    keys.iter().copied().collect()
}

fn btree_set(keys: &[u32]) -> AllocxSet<u32, SystemAllocator> {
    let mut set = AllocxSet::new_in(SystemAllocator::new());
    for key in keys {
        set.try_insert(*key).expect("BTreeSet setup");
    }
    set
}

fn bplus_set(keys: &[u32]) -> BPlusTreeSet<u32, SystemAllocator> {
    let mut set = BPlusTreeSet::new_in(SystemAllocator::new());
    for key in keys {
        set.try_insert(*key).expect("BPlusTreeSet setup");
    }
    set
}

fn timed_std_get_mut(keys: &[u32]) -> u128 {
    let mut map = std_map(keys);
    let start = Instant::now();
    for key in keys {
        if let Some(value) = map.get_mut(key) {
            *value = value.wrapping_add(1);
        }
    }
    black_box(&map);
    start.elapsed().as_nanos()
}

fn timed_btree_get_mut(keys: &[u32]) -> u128 {
    let mut map = btree_map(keys);
    let start = Instant::now();
    for key in keys {
        if let Some(value) = map.get_mut(key) {
            *value = value.wrapping_add(1);
        }
    }
    black_box(&map);
    start.elapsed().as_nanos()
}

fn timed_bplus_get_mut(keys: &[u32]) -> u128 {
    let mut map = bplus_map(keys);
    let start = Instant::now();
    for key in keys {
        if let Some(value) = map.get_mut(key) {
            *value = value.wrapping_add(1);
        }
    }
    black_box(&map);
    start.elapsed().as_nanos()
}

fn timed_std_pop_first(keys: &[u32]) -> u128 {
    let mut map = std_map(keys);
    let start = Instant::now();
    while let Some(entry) = map.pop_first() {
        black_box(entry);
    }
    start.elapsed().as_nanos()
}

fn timed_btree_pop_first(keys: &[u32]) -> u128 {
    let mut map = btree_map(keys);
    let start = Instant::now();
    while let Some(entry) = map.pop_first() {
        black_box(entry);
    }
    start.elapsed().as_nanos()
}

fn timed_bplus_pop_first(keys: &[u32]) -> u128 {
    let mut map = bplus_map(keys);
    let start = Instant::now();
    while let Some(entry) = map.pop_first() {
        black_box(entry);
    }
    start.elapsed().as_nanos()
}

fn timed_std_pop_last(keys: &[u32]) -> u128 {
    let mut map = std_map(keys);
    let start = Instant::now();
    while let Some(entry) = map.pop_last() {
        black_box(entry);
    }
    start.elapsed().as_nanos()
}

fn timed_btree_pop_last(keys: &[u32]) -> u128 {
    let mut map = btree_map(keys);
    let start = Instant::now();
    while let Some(entry) = map.pop_last() {
        black_box(entry);
    }
    start.elapsed().as_nanos()
}

fn timed_bplus_pop_last(keys: &[u32]) -> u128 {
    let mut map = bplus_map(keys);
    let start = Instant::now();
    while let Some(entry) = map.pop_last() {
        black_box(entry);
    }
    start.elapsed().as_nanos()
}

fn timed_std_clone(keys: &[u32]) -> u128 {
    let map = std_map(keys);
    let start = Instant::now();
    let clone = map.clone();
    black_box(clone.len());
    start.elapsed().as_nanos()
}

fn timed_btree_clone(keys: &[u32]) -> u128 {
    let map = btree_map(keys);
    let start = Instant::now();
    let clone = map
        .try_clone_in(SystemAllocator::new())
        .expect("BTreeMap clone");
    black_box(clone.len());
    start.elapsed().as_nanos()
}

fn timed_bplus_clone(keys: &[u32]) -> u128 {
    let map = bplus_map(keys);
    let start = Instant::now();
    let clone = map
        .try_clone_in(SystemAllocator::new())
        .expect("BPlusTreeMap clone");
    black_box(clone.len());
    start.elapsed().as_nanos()
}

fn timed_std_clear(keys: &[u32]) -> u128 {
    let mut map = std_map(keys);
    let start = Instant::now();
    map.clear();
    start.elapsed().as_nanos()
}

fn timed_btree_clear(keys: &[u32]) -> u128 {
    let mut map = btree_map(keys);
    let start = Instant::now();
    map.clear();
    start.elapsed().as_nanos()
}

fn timed_bplus_clear(keys: &[u32]) -> u128 {
    let mut map = bplus_map(keys);
    let start = Instant::now();
    map.clear();
    start.elapsed().as_nanos()
}

fn timed_std_iterate(keys: &[u32]) -> u128 {
    let map = std_map(keys);
    let start = Instant::now();
    black_box(map.iter().map(|pair| pair.1).sum::<u32>());
    start.elapsed().as_nanos()
}

fn timed_btree_iterate(keys: &[u32]) -> u128 {
    let map = btree_map(keys);
    let start = Instant::now();
    black_box(map.iter().map(|pair| *pair.1).sum::<u32>());
    start.elapsed().as_nanos()
}

fn timed_bplus_iterate(keys: &[u32]) -> u128 {
    let map = bplus_map(keys);
    let start = Instant::now();
    black_box(map.iter().map(|pair| *pair.1).sum::<u32>());
    start.elapsed().as_nanos()
}

fn timed_std_nth(keys: &[u32]) -> u128 {
    let map = std_map(keys);
    let mut iterator = map.iter();
    let index = keys.len() / 2;
    let start = Instant::now();
    black_box(iterator.nth(index).map(|(key, value)| (*key, *value)));
    start.elapsed().as_nanos()
}

fn timed_btree_nth(keys: &[u32]) -> u128 {
    let map = btree_map(keys);
    let mut iterator = map.iter();
    let index = keys.len() / 2;
    let start = Instant::now();
    black_box(iterator.nth(index).map(|(key, value)| (*key, *value)));
    start.elapsed().as_nanos()
}

fn timed_bplus_nth(keys: &[u32]) -> u128 {
    let map = bplus_map(keys);
    let mut iterator = map.iter();
    let index = keys.len() / 2;
    let start = Instant::now();
    black_box(iterator.nth(index).map(|(key, value)| (*key, *value)));
    start.elapsed().as_nanos()
}

fn timed_std_nth_back(keys: &[u32]) -> u128 {
    let map = std_map(keys);
    let mut iterator = map.iter();
    let index = keys.len() / 2;
    let start = Instant::now();
    black_box(iterator.nth_back(index).map(|(key, value)| (*key, *value)));
    start.elapsed().as_nanos()
}

fn timed_btree_nth_back(keys: &[u32]) -> u128 {
    let map = btree_map(keys);
    let mut iterator = map.iter();
    let index = keys.len() / 2;
    let start = Instant::now();
    black_box(iterator.nth_back(index).map(|(key, value)| (*key, *value)));
    start.elapsed().as_nanos()
}

fn timed_bplus_nth_back(keys: &[u32]) -> u128 {
    let map = bplus_map(keys);
    let mut iterator = map.iter();
    let index = keys.len() / 2;
    let start = Instant::now();
    black_box(iterator.nth_back(index).map(|(key, value)| (*key, *value)));
    start.elapsed().as_nanos()
}

fn timed_std_interleaved_ends(keys: &[u32]) -> u128 {
    let map = std_map(keys);
    let mut iterator = map.iter();
    let mut remaining = map.len();
    let start = Instant::now();
    while remaining > 0 {
        black_box(iterator.next());
        remaining -= 1;
        if remaining > 0 {
            black_box(iterator.next_back());
            remaining -= 1;
        }
    }
    start.elapsed().as_nanos()
}

fn timed_btree_interleaved_ends(keys: &[u32]) -> u128 {
    let map = btree_map(keys);
    let mut iterator = map.iter();
    let mut remaining = map.len();
    let start = Instant::now();
    while remaining > 0 {
        black_box(iterator.next());
        remaining -= 1;
        if remaining > 0 {
            black_box(iterator.next_back());
            remaining -= 1;
        }
    }
    start.elapsed().as_nanos()
}

fn timed_bplus_interleaved_ends(keys: &[u32]) -> u128 {
    let map = bplus_map(keys);
    let mut iterator = map.iter();
    let mut remaining = map.len();
    let start = Instant::now();
    while remaining > 0 {
        black_box(iterator.next());
        remaining -= 1;
        if remaining > 0 {
            black_box(iterator.next_back());
            remaining -= 1;
        }
    }
    start.elapsed().as_nanos()
}

fn timed_std_set_pop_first(keys: &[u32]) -> u128 {
    let mut set = std_set(keys);
    let start = Instant::now();
    while let Some(value) = set.pop_first() {
        black_box(value);
    }
    start.elapsed().as_nanos()
}

fn timed_btree_set_pop_first(keys: &[u32]) -> u128 {
    let mut set = btree_set(keys);
    let start = Instant::now();
    while let Some(value) = set.pop_first() {
        black_box(value);
    }
    start.elapsed().as_nanos()
}

fn timed_bplus_set_pop_first(keys: &[u32]) -> u128 {
    let mut set = bplus_set(keys);
    let start = Instant::now();
    while let Some(value) = set.pop_first() {
        black_box(value);
    }
    start.elapsed().as_nanos()
}

fn timed_std_set_pop_last(keys: &[u32]) -> u128 {
    let mut set = std_set(keys);
    let start = Instant::now();
    while let Some(value) = set.pop_last() {
        black_box(value);
    }
    start.elapsed().as_nanos()
}

fn timed_btree_set_pop_last(keys: &[u32]) -> u128 {
    let mut set = btree_set(keys);
    let start = Instant::now();
    while let Some(value) = set.pop_last() {
        black_box(value);
    }
    start.elapsed().as_nanos()
}

fn timed_bplus_set_pop_last(keys: &[u32]) -> u128 {
    let mut set = bplus_set(keys);
    let start = Instant::now();
    while let Some(value) = set.pop_last() {
        black_box(value);
    }
    start.elapsed().as_nanos()
}

fn timed_std_set_iterate(keys: &[u32]) -> u128 {
    let set = std_set(keys);
    let start = Instant::now();
    black_box(set.iter().copied().sum::<u32>());
    start.elapsed().as_nanos()
}

fn timed_btree_set_iterate(keys: &[u32]) -> u128 {
    let set = btree_set(keys);
    let start = Instant::now();
    black_box(set.iter().copied().sum::<u32>());
    start.elapsed().as_nanos()
}

fn timed_bplus_set_iterate(keys: &[u32]) -> u128 {
    let set = bplus_set(keys);
    let start = Instant::now();
    black_box(set.iter().copied().sum::<u32>());
    start.elapsed().as_nanos()
}

fn timed_std_set_nth(keys: &[u32]) -> u128 {
    let set = std_set(keys);
    let mut iterator = set.iter();
    let index = keys.len() / 2;
    let start = Instant::now();
    black_box(iterator.nth(index).copied());
    start.elapsed().as_nanos()
}

fn timed_btree_set_nth(keys: &[u32]) -> u128 {
    let set = btree_set(keys);
    let mut iterator = set.iter();
    let index = keys.len() / 2;
    let start = Instant::now();
    black_box(iterator.nth(index).copied());
    start.elapsed().as_nanos()
}

fn timed_bplus_set_nth(keys: &[u32]) -> u128 {
    let set = bplus_set(keys);
    let mut iterator = set.iter();
    let index = keys.len() / 2;
    let start = Instant::now();
    black_box(iterator.nth(index).copied());
    start.elapsed().as_nanos()
}

fn timed_std_set_nth_back(keys: &[u32]) -> u128 {
    let set = std_set(keys);
    let mut iterator = set.iter();
    let index = keys.len() / 2;
    let start = Instant::now();
    black_box(iterator.nth_back(index).copied());
    start.elapsed().as_nanos()
}

fn timed_btree_set_nth_back(keys: &[u32]) -> u128 {
    let set = btree_set(keys);
    let mut iterator = set.iter();
    let index = keys.len() / 2;
    let start = Instant::now();
    black_box(iterator.nth_back(index).copied());
    start.elapsed().as_nanos()
}

fn timed_bplus_set_nth_back(keys: &[u32]) -> u128 {
    let set = bplus_set(keys);
    let mut iterator = set.iter();
    let index = keys.len() / 2;
    let start = Instant::now();
    black_box(iterator.nth_back(index).copied());
    start.elapsed().as_nanos()
}

fn timed_std_set_interleaved_ends(keys: &[u32]) -> u128 {
    let set = std_set(keys);
    let mut iterator = set.iter();
    let mut remaining = set.len();
    let start = Instant::now();
    while remaining > 0 {
        black_box(iterator.next());
        remaining -= 1;
        if remaining > 0 {
            black_box(iterator.next_back());
            remaining -= 1;
        }
    }
    start.elapsed().as_nanos()
}

fn timed_btree_set_interleaved_ends(keys: &[u32]) -> u128 {
    let set = btree_set(keys);
    let mut iterator = set.iter();
    let mut remaining = set.len();
    let start = Instant::now();
    while remaining > 0 {
        black_box(iterator.next());
        remaining -= 1;
        if remaining > 0 {
            black_box(iterator.next_back());
            remaining -= 1;
        }
    }
    start.elapsed().as_nanos()
}

fn timed_bplus_set_interleaved_ends(keys: &[u32]) -> u128 {
    let set = bplus_set(keys);
    let mut iterator = set.iter();
    let mut remaining = set.len();
    let start = Instant::now();
    while remaining > 0 {
        black_box(iterator.next());
        remaining -= 1;
        if remaining > 0 {
            black_box(iterator.next_back());
            remaining -= 1;
        }
    }
    start.elapsed().as_nanos()
}
