use std::{
    collections::{BTreeMap as StdMap, BTreeSet as StdSet},
    hint::black_box,
    time::Instant,
};

use allocx::{
    bplus::{BPlusTreeMap, BPlusTreeSet},
    btree::{BTreeMap as AllocxMap, BTreeSet as AllocxSet},
};

use crate::common::SystemAllocator;

fn range_bounds(keys: &[u32]) -> (u32, u32) {
    let start = keys.len() as u32 / 4;
    let end = (keys.len() as u32 * 3 / 4).max(start);
    (start, end)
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

pub(super) struct RangeOps;

impl RangeOps {
    pub(super) fn timed_std_range_hit(keys: &[u32]) -> u128 {
        let map = std_map(keys);
        let (start_key, end_key) = range_bounds(keys);
        let start = Instant::now();
        black_box(
            map.range(start_key..=end_key)
                .map(|pair| pair.1)
                .sum::<u32>(),
        );
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_btree_range_hit(keys: &[u32]) -> u128 {
        let map = btree_map(keys);
        let (start_key, end_key) = range_bounds(keys);
        let start = Instant::now();
        let range = map
            .try_range(start_key..=end_key)
            .expect("valid BTreeMap range");
        black_box(range.map(|pair| *pair.1).sum::<u32>());
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_bplus_range_hit(keys: &[u32]) -> u128 {
        let map = bplus_map(keys);
        let (start_key, end_key) = range_bounds(keys);
        let start = Instant::now();
        let range = map
            .try_range(start_key..=end_key)
            .expect("valid BPlusTreeMap range");
        black_box(range.map(|pair| *pair.1).sum::<u32>());
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_std_range_nth(keys: &[u32]) -> u128 {
        let map = std_map(keys);
        let (start_key, end_key) = range_bounds(keys);
        let index = ((end_key - start_key) / 2) as usize;
        let start = Instant::now();
        black_box(
            map.range(start_key..=end_key)
                .nth(index)
                .map(|(key, value)| (*key, *value)),
        );
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_btree_range_nth(keys: &[u32]) -> u128 {
        let map = btree_map(keys);
        let (start_key, end_key) = range_bounds(keys);
        let index = ((end_key - start_key) / 2) as usize;
        let start = Instant::now();
        black_box(
            map.try_range(start_key..=end_key)
                .expect("valid BTreeMap range")
                .nth(index)
                .map(|(key, value)| (*key, *value)),
        );
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_bplus_range_nth(keys: &[u32]) -> u128 {
        let map = bplus_map(keys);
        let (start_key, end_key) = range_bounds(keys);
        let index = ((end_key - start_key) / 2) as usize;
        let start = Instant::now();
        black_box(
            map.try_range(start_key..=end_key)
                .expect("valid BPlusTreeMap range")
                .nth(index)
                .map(|(key, value)| (*key, *value)),
        );
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_std_range_nth_back(keys: &[u32]) -> u128 {
        let map = std_map(keys);
        let (start_key, end_key) = range_bounds(keys);
        let index = ((end_key - start_key) / 2) as usize;
        let start = Instant::now();
        black_box(
            map.range(start_key..=end_key)
                .nth_back(index)
                .map(|(key, value)| (*key, *value)),
        );
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_btree_range_nth_back(keys: &[u32]) -> u128 {
        let map = btree_map(keys);
        let (start_key, end_key) = range_bounds(keys);
        let index = ((end_key - start_key) / 2) as usize;
        let start = Instant::now();
        black_box(
            map.try_range(start_key..=end_key)
                .expect("valid BTreeMap range")
                .nth_back(index)
                .map(|(key, value)| (*key, *value)),
        );
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_bplus_range_nth_back(keys: &[u32]) -> u128 {
        let map = bplus_map(keys);
        let (start_key, end_key) = range_bounds(keys);
        let index = ((end_key - start_key) / 2) as usize;
        let start = Instant::now();
        black_box(
            map.try_range(start_key..=end_key)
                .expect("valid BPlusTreeMap range")
                .nth_back(index)
                .map(|(key, value)| (*key, *value)),
        );
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_std_range_miss(keys: &[u32]) -> u128 {
        let map = std_map(keys);
        let start_key = keys.len() as u32 + 1;
        let end_key = start_key + 128;
        let start = Instant::now();
        black_box(map.range(start_key..=end_key).count());
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_btree_range_miss(keys: &[u32]) -> u128 {
        let map = btree_map(keys);
        let start_key = keys.len() as u32 + 1;
        let end_key = start_key + 128;
        let start = Instant::now();
        let range = map
            .try_range(start_key..=end_key)
            .expect("valid BTreeMap range");
        black_box(range.count());
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_bplus_range_miss(keys: &[u32]) -> u128 {
        let map = bplus_map(keys);
        let start_key = keys.len() as u32 + 1;
        let end_key = start_key + 128;
        let start = Instant::now();
        let range = map
            .try_range(start_key..=end_key)
            .expect("valid BPlusTreeMap range");
        black_box(range.count());
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_std_set_range_hit(keys: &[u32]) -> u128 {
        let set = std_set(keys);
        let (start_key, end_key) = range_bounds(keys);
        let start = Instant::now();
        black_box(set.range(start_key..=end_key).count());
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_btree_set_range_hit(keys: &[u32]) -> u128 {
        let set = btree_set(keys);
        let (start_key, end_key) = range_bounds(keys);
        let start = Instant::now();
        let range = set
            .try_range(start_key..=end_key)
            .expect("valid BTreeSet range");
        black_box(range.count());
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_bplus_set_range_hit(keys: &[u32]) -> u128 {
        let set = bplus_set(keys);
        let (start_key, end_key) = range_bounds(keys);
        let start = Instant::now();
        let range = set
            .try_range(start_key..=end_key)
            .expect("valid BPlusTreeSet range");
        black_box(range.count());
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_std_set_range_nth(keys: &[u32]) -> u128 {
        let set = std_set(keys);
        let (start_key, end_key) = range_bounds(keys);
        let index = ((end_key - start_key) / 2) as usize;
        let start = Instant::now();
        black_box(set.range(start_key..=end_key).nth(index).copied());
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_btree_set_range_nth(keys: &[u32]) -> u128 {
        let set = btree_set(keys);
        let (start_key, end_key) = range_bounds(keys);
        let index = ((end_key - start_key) / 2) as usize;
        let start = Instant::now();
        black_box(
            set.try_range(start_key..=end_key)
                .expect("valid BTreeSet range")
                .nth(index)
                .copied(),
        );
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_bplus_set_range_nth(keys: &[u32]) -> u128 {
        let set = bplus_set(keys);
        let (start_key, end_key) = range_bounds(keys);
        let index = ((end_key - start_key) / 2) as usize;
        let start = Instant::now();
        black_box(
            set.try_range(start_key..=end_key)
                .expect("valid BPlusTreeSet range")
                .nth(index)
                .copied(),
        );
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_std_set_range_nth_back(keys: &[u32]) -> u128 {
        let set = std_set(keys);
        let (start_key, end_key) = range_bounds(keys);
        let index = ((end_key - start_key) / 2) as usize;
        let start = Instant::now();
        black_box(set.range(start_key..=end_key).nth_back(index).copied());
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_btree_set_range_nth_back(keys: &[u32]) -> u128 {
        let set = btree_set(keys);
        let (start_key, end_key) = range_bounds(keys);
        let index = ((end_key - start_key) / 2) as usize;
        let start = Instant::now();
        black_box(
            set.try_range(start_key..=end_key)
                .expect("valid BTreeSet range")
                .nth_back(index)
                .copied(),
        );
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_bplus_set_range_nth_back(keys: &[u32]) -> u128 {
        let set = bplus_set(keys);
        let (start_key, end_key) = range_bounds(keys);
        let index = ((end_key - start_key) / 2) as usize;
        let start = Instant::now();
        black_box(
            set.try_range(start_key..=end_key)
                .expect("valid BPlusTreeSet range")
                .nth_back(index)
                .copied(),
        );
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_std_set_range_miss(keys: &[u32]) -> u128 {
        let set = std_set(keys);
        let start_key = keys.len() as u32 + 1;
        let end_key = start_key + 128;
        let start = Instant::now();
        black_box(set.range(start_key..=end_key).count());
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_btree_set_range_miss(keys: &[u32]) -> u128 {
        let set = btree_set(keys);
        let start_key = keys.len() as u32 + 1;
        let end_key = start_key + 128;
        let start = Instant::now();
        let range = set
            .try_range(start_key..=end_key)
            .expect("valid BTreeSet range");
        black_box(range.count());
        start.elapsed().as_nanos()
    }

    pub(super) fn timed_bplus_set_range_miss(keys: &[u32]) -> u128 {
        let set = bplus_set(keys);
        let start_key = keys.len() as u32 + 1;
        let end_key = start_key + 128;
        let start = Instant::now();
        let range = set
            .try_range(start_key..=end_key)
            .expect("valid BPlusTreeSet range");
        black_box(range.count());
        start.elapsed().as_nanos()
    }
}
