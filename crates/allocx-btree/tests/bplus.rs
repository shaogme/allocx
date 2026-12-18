#[path = "bplus/insert_moves.rs"]
mod insert_moves;

use core::{
    cmp::Ordering,
    num::NonZeroUsize,
    ops::Bound,
    ptr::NonNull,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering},
};
use std::{
    alloc::{alloc, dealloc},
    collections::{BTreeMap as OracleMap, BTreeSet as OracleSet},
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
    thread,
    vec::Vec,
};

use allocx_btree::{BTreeMap, BTreeSet, InsertOutcome, RangeError, SetInsertOutcome};
use allocx_core::{
    AllocError, AllocGoal, Allocate, Inspect, InspectCounter, InspectNode, InspectOutput,
    LiveBlock, MemoryStats, Release, ReserveError,
};
use allocx_testkit::{FaultInjectingAllocator, ModelAllocator, ModelConfig};

struct CountingAllocator {
    allocations: AtomicUsize,
    releases: AtomicUsize,
    reject_in: AtomicUsize,
}

#[derive(Clone)]
struct SharedCountingAllocator {
    inner: Arc<CountingAllocator>,
}

static KEY_COMPARISONS: AtomicUsize = AtomicUsize::new(0);

fn test_leaf_capacity() -> usize {
    64
}

// Miri checks the extremes and both sides of the midpoint; native runs still
// cover every physical insertion position with the production node geometry.
fn exercise_gap(index: usize, last: usize) -> bool {
    !cfg!(miri) || index <= 1 || index + 1 >= last || index.abs_diff(last / 2) <= 1
}

struct CountedKey(u32);

struct BorrowedEntryKeys {
    first: i32,
    middle: i32,
    last: i32,
}

struct MutableRangeKeys {
    first: i32,
    last: i32,
    middle: i32,
    back: i32,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct WideSearchKey([u64; 4]);

impl WideSearchKey {
    fn for_value(value: u64) -> Self {
        Self([value, value ^ 0x55, value ^ 0xaa, value])
    }
}

impl CountingAllocator {
    fn new() -> Self {
        Self {
            allocations: AtomicUsize::new(0),
            releases: AtomicUsize::new(0),
            reject_in: AtomicUsize::new(0),
        }
    }

    fn live_blocks(&self) -> usize {
        self.allocations
            .load(AtomicOrdering::Relaxed)
            .saturating_sub(self.releases.load(AtomicOrdering::Relaxed))
    }
}

impl PartialEq for CountedKey {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for CountedKey {}

impl PartialOrd for CountedKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for CountedKey {
    fn cmp(&self, other: &Self) -> Ordering {
        KEY_COMPARISONS.fetch_add(1, AtomicOrdering::Relaxed);
        self.0.cmp(&other.0)
    }
}

// SAFETY: System allocation preserves the exact non-zero layout and returns independent live blocks.
unsafe impl Allocate for CountingAllocator {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        if self
            .reject_in
            .try_update(AtomicOrdering::Relaxed, AtomicOrdering::Relaxed, |left| {
                left.checked_sub(1)
            })
            == Ok(1)
        {
            return Err(AllocError::exhausted());
        }
        let request = goal.request();
        // SAFETY: AllocRequest contains a valid non-zero layout accepted by the global allocator.
        let pointer = unsafe { alloc(*request.layout()) };
        let pointer = NonNull::new(pointer).ok_or_else(AllocError::exhausted)?;
        self.allocations.fetch_add(1, AtomicOrdering::Relaxed);
        // SAFETY: This allocator grants only the fresh allocation's exact layout.
        Ok(unsafe { LiveBlock::issue(pointer, goal, request.layout().size()) })
    }
}

// SAFETY: Each released pointer is paired with the exact layout used by Allocate.
unsafe impl Release for CountingAllocator {
    unsafe fn release(&self, block: LiveBlock) {
        let request = block.request();
        self.releases.fetch_add(1, AtomicOrdering::Relaxed);
        // SAFETY: The tree releases each live block once with its original allocation request.
        unsafe { dealloc(block.pointer().as_ptr(), *request.layout()) };
    }
}

// SAFETY: The shared wrapper delegates allocation to the same counting allocator instance.
unsafe impl Allocate for SharedCountingAllocator {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.inner.try_allocate(goal)
    }
}

// SAFETY: Each block is returned to the exact allocator instance that originally allocated it.
unsafe impl Release for SharedCountingAllocator {
    unsafe fn release(&self, block: LiveBlock) {
        // SAFETY: The map retains a shared owner of the same counting allocator until release.
        unsafe { self.inner.release(block) };
    }
}

fn allocator() -> ModelAllocator {
    match ModelAllocator::new(ModelConfig {
        region_bytes: 2_000_000,
        max_alignment: 256,
        max_metadata_records: if cfg!(miri) { 64 } else { 1_024 },
    }) {
        Ok(allocator) => allocator,
        Err(error) => panic!("model allocator setup failed: {error}"),
    }
}

fn inner_stats<A: Inspect>(allocator: &A) -> MemoryStats {
    let mut nodes: [Option<InspectNode>; 2] = [None; 2];
    let mut counters: [Option<InspectCounter>; 0] = [];
    let Ok(mut output) = InspectOutput::new(&mut nodes, &mut counters) else {
        return MemoryStats::default();
    };
    output.capture(allocator);
    output
        .nodes()
        .last()
        .and_then(Option::as_ref)
        .map_or_else(MemoryStats::default, |node| node.stats())
}

fn shuffled_keys(length: i32) -> Vec<i32> {
    let mut keys: Vec<i32> = (0..length).collect();
    let mut state = 0x4d59_5df4_d0f3_3173_u64;
    let mut index = keys.len();
    while index > 1 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        keys.swap(index - 1, (state as usize) % index);
        index -= 1;
    }
    keys
}

fn first_split_key() -> i32 {
    let mut map = BTreeMap::new_in(CountingAllocator::new());
    for key in 0..1_000_000_i32 {
        let blocks_before = map.allocator().live_blocks();
        assert!(map.try_insert(key, key).is_ok());
        if map.allocator().live_blocks().saturating_sub(blocks_before) >= 2 {
            return key;
        }
    }
    panic!("the leaf must split before one million entries");
}

#[test]
fn leaf_uses_all_storage_slots_before_splitting() {
    assert_eq!(first_split_key() as usize, test_leaf_capacity());
}

#[test]
fn non_clone_keys_survive_splits_search_and_removal() {
    let mut map = BTreeMap::new_in(CountingAllocator::new());
    let mut set = BTreeSet::new_in(CountingAllocator::new());
    for value in 0..130 {
        assert!(map.try_insert(CountedKey(value), value).is_ok());
        assert!(set.try_insert(CountedKey(value)).is_ok());
    }

    KEY_COMPARISONS.store(0, AtomicOrdering::Relaxed);
    assert_eq!(map.get(&CountedKey(84)), Some(&84));
    assert!(KEY_COMPARISONS.load(AtomicOrdering::Relaxed) > 1);
    assert_eq!(
        map.remove_entry(&CountedKey(84))
            .map(|(key, value)| (key.0, value)),
        Some((84, 84))
    );
    assert!(set.contains(&CountedKey(84)));
    assert_eq!(set.take(&CountedKey(84)).map(|key| key.0), Some(84));
}

#[test]
fn large_payload_node_initialization_fits_a_small_stack() {
    let worker = thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let mut map = BTreeMap::new_in(CountingAllocator::new());
            assert!(matches!(
                map.try_insert([1_u8; 4_096], [2_u8; 4_096]),
                Ok(InsertOutcome::Inserted)
            ));
            assert_eq!(map.get(&[1_u8; 4_096]).map(|value| value[0]), Some(2));
        })
        .expect("small-stack worker should start");
    assert!(worker.join().is_ok());
}

#[test]
fn above_threshold_payload_split_and_replacement_fit_a_small_stack() {
    let worker = thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let mut map = BTreeMap::new_in(CountingAllocator::new());
            for value in 0..=64_u8 {
                assert!(matches!(
                    map.try_insert([value; 257], [value.wrapping_add(1); 256]),
                    Ok(InsertOutcome::Inserted)
                ));
            }
            assert_eq!(map.len(), 65);
            assert_eq!(map.get(&[1_u8; 257]).map(|value| value[0]), Some(2));
            assert_eq!(map.get(&[64_u8; 257]).map(|value| value[0]), Some(65));
            match map.try_insert([1_u8; 257], [99_u8; 256]) {
                Ok(InsertOutcome::Replaced {
                    unused_key,
                    old_value,
                }) => {
                    assert_eq!(unused_key, [1_u8; 257]);
                    assert_eq!(old_value, [2_u8; 256]);
                }
                Ok(InsertOutcome::Inserted) => panic!("occupied key was inserted"),
                Err(error) => panic!("above-threshold replacement failed: {error:?}"),
            }
            assert_eq!(map.get(&[1_u8; 257]).map(|value| value[0]), Some(99));
        })
        .expect("small-stack worker should start");
    assert!(worker.join().is_ok());
}

#[test]
fn threshold_sized_payload_split_and_replacement_fit_a_small_stack() {
    let worker = thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let mut map = BTreeMap::new_in(CountingAllocator::new());
            for value in 0..=64_u8 {
                assert!(matches!(
                    map.try_insert([value; 256], [value.wrapping_add(1); 256]),
                    Ok(InsertOutcome::Inserted)
                ));
            }
            assert_eq!(map.len(), 65);
            assert_eq!(map.get(&[1_u8; 256]).map(|value| value[0]), Some(2));
            match map.try_insert([1_u8; 256], [99_u8; 256]) {
                Ok(InsertOutcome::Replaced {
                    unused_key,
                    old_value,
                }) => {
                    assert_eq!(unused_key, [1_u8; 256]);
                    assert_eq!(old_value, [2_u8; 256]);
                }
                Ok(InsertOutcome::Inserted) => panic!("occupied key was inserted"),
                Err(error) => panic!("threshold-sized replacement failed: {error:?}"),
            }
            assert_eq!(map.get(&[1_u8; 256]).map(|value| value[0]), Some(99));
        })
        .expect("small-stack worker should start");
    assert!(worker.join().is_ok());
}

#[test]
fn small_payload_insertions_and_replacements_match_std_across_levels() {
    let mut map = BTreeMap::new_in(allocator());
    let mut map_oracle = OracleMap::new();
    let mut set = BTreeSet::new_in(allocator());
    let mut set_oracle = OracleSet::new();
    let keys = shuffled_keys(if cfg!(miri) { 193 } else { 4_096 });

    for key in keys.iter().copied() {
        assert!(matches!(
            map.try_insert(key, key * 7),
            Ok(InsertOutcome::Inserted)
        ));
        assert!(matches!(
            set.try_insert(key),
            Ok(SetInsertOutcome::Inserted)
        ));
        map_oracle.insert(key, key * 7);
        set_oracle.insert(key);
    }

    let removed_keys: Vec<i32> = (0..(if cfg!(miri) { 193 } else { 4_096 }))
        .filter(|key| key % 3 == 1)
        .collect();
    for key in &removed_keys {
        assert_eq!(map.remove_entry(key), map_oracle.remove_entry(key));
        assert_eq!(set.remove(key), set_oracle.remove(key));
    }

    for key in removed_keys.iter().rev().copied() {
        let value = -key;
        let previous = map_oracle.insert(key, value);
        assert!(previous.is_none());
        assert!(matches!(
            map.try_insert(key, value),
            Ok(InsertOutcome::Inserted)
        ));
        assert!(set_oracle.insert(key));
        assert!(matches!(
            set.try_insert(key),
            Ok(SetInsertOutcome::Inserted)
        ));
    }

    for key in keys {
        let value = key * 13;
        let previous = map_oracle.insert(key, value);
        match map.try_insert(key, value) {
            Ok(InsertOutcome::Inserted) => assert_eq!(previous, None),
            Ok(InsertOutcome::Replaced {
                unused_key,
                old_value,
            }) => {
                assert_eq!(unused_key, key);
                assert_eq!(Some(old_value), previous);
            }
            Err(error) => panic!("bounded differential insert failed: {error:?}"),
        }
        assert!(!set_oracle.insert(key));
        match set.try_insert(key) {
            Ok(SetInsertOutcome::AlreadyPresent(unused_key)) => assert_eq!(unused_key, key),
            Ok(SetInsertOutcome::Inserted) => panic!("duplicate set value was inserted"),
            Err(error) => panic!("bounded differential set insert failed: {error:?}"),
        }
    }

    assert_eq!(
        map.iter()
            .map(|(key, value)| (*key, *value))
            .collect::<Vec<_>>(),
        map_oracle.into_iter().collect::<Vec<_>>()
    );
    assert_eq!(
        set.iter().copied().collect::<Vec<_>>(),
        set_oracle.into_iter().collect::<Vec<_>>()
    );
}

#[test]
fn wide_key_lookups_match_map_and_set_results_after_multi_level_splits() {
    let mut map = BTreeMap::new_in(allocator());
    let mut set = BTreeSet::new_in(allocator());
    let len = if cfg!(miri) { 193 } else { 8_192_u64 };
    for value in (0..len).rev() {
        let key = WideSearchKey::for_value(value);
        assert!(map.try_insert(key, [value; 4]).is_ok());
        assert!(set.try_insert(key).is_ok());
    }

    for value in 0..len {
        let key = WideSearchKey::for_value(value);
        assert_eq!(map.get(&key), Some(&[value; 4]));
        assert_eq!(set.get(&key), Some(&key));

        let absent = WideSearchKey([value, (value ^ 0x55) ^ 1, value ^ 0xaa, value]);
        assert_eq!(map.get(&absent), None);
        assert_eq!(set.get(&absent), None);
    }
}

#[test]
fn single_leaf_split_and_separator_route_preserve_entries() {
    let split_key = first_split_key();
    let mut map = BTreeMap::new_in(allocator());
    for key in 0..=split_key {
        assert!(map.try_insert(key, key * 7).is_ok());
    }

    assert_eq!(map.len(), split_key as usize + 1);
    assert_eq!(map.get(&split_key), Some(&(split_key * 7)));
    assert_eq!(
        map.iter()
            .map(|(key, value)| (*key, *value))
            .collect::<Vec<_>>(),
        (0..=split_key)
            .map(|key| (key, key * 7))
            .collect::<Vec<_>>()
    );
}

#[test]
fn map_randomized_operations_match_std_and_rebalance_multiple_levels() {
    let mut map = BTreeMap::new_in(allocator());
    let mut oracle = OracleMap::new();
    let keys = shuffled_keys(if cfg!(miri) { 193 } else { 6_000 });
    for key in keys.iter().copied() {
        assert!(matches!(
            map.try_insert(key, key * 9),
            Ok(InsertOutcome::Inserted)
        ));
        oracle.insert(key, key * 9);
    }
    assert_eq!(map.len(), oracle.len());
    assert_eq!(
        map.iter()
            .map(|(key, value)| (*key, *value))
            .collect::<Vec<_>>(),
        oracle
            .iter()
            .map(|(key, value)| (*key, *value))
            .collect::<Vec<_>>()
    );
    assert_eq!(map.first_key_value(), oracle.first_key_value());
    assert_eq!(map.last_key_value(), oracle.last_key_value());
    for key in keys {
        assert_eq!(map.remove_entry(&key), oracle.remove_entry(&key));
        if key % 97 == 0 {
            assert_eq!(
                map.iter()
                    .map(|(key, value)| (*key, *value))
                    .collect::<Vec<_>>(),
                oracle
                    .iter()
                    .map(|(key, value)| (*key, *value))
                    .collect::<Vec<_>>()
            );
        }
    }
    assert!(map.is_empty());
    assert_eq!(inner_stats(map.allocator()).live_blocks(), Some(0));
}

#[test]
fn masked_search_boundaries_match_std_after_randomized_splits() {
    let mut map = BTreeMap::new_in(allocator());
    let mut map_oracle = OracleMap::new();
    let mut set = BTreeSet::new_in(allocator());
    let mut set_oracle = OracleSet::new();

    let len = if cfg!(miri) { 193 } else { 4_096 };
    for key in shuffled_keys(len) {
        let even_key = key * 2;
        assert!(map.try_insert(even_key, even_key * 7).is_ok());
        assert!(set.try_insert(even_key).is_ok());
        map_oracle.insert(even_key, even_key * 7);
        set_oracle.insert(even_key);
    }

    for query in -1..=len * 2 {
        assert_eq!(map.get(&query), map_oracle.get(&query));
        assert_eq!(set.contains(&query), set_oracle.contains(&query));
    }

    for key in (1..len * 2).step_by(2) {
        assert!(map.try_insert(key, key * 7).is_ok());
        assert!(set.try_insert(key).is_ok());
        map_oracle.insert(key, key * 7);
        set_oracle.insert(key);
    }

    for query in -1..=len * 2 {
        assert_eq!(map.get(&query), map_oracle.get(&query));
        assert_eq!(set.contains(&query), set_oracle.contains(&query));
    }
}

#[test]
fn descending_insertions_keep_wrapped_leaf_prefix_sorted() {
    let mut map = BTreeMap::new_in(allocator());
    for key in (0..(if cfg!(miri) { 193 } else { 4_096_i32 })).rev() {
        assert!(matches!(
            map.try_insert(key, key * 7),
            Ok(InsertOutcome::Inserted)
        ));
    }

    let actual: Vec<(i32, i32)> = map.iter().map(|(key, value)| (*key, *value)).collect();
    let expected: Vec<(i32, i32)> = (0..(if cfg!(miri) { 193 } else { 4_096_i32 }))
        .map(|key| (key, key * 7))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn slot_directory_leaf_split_preserves_rotated_keys_and_values() {
    let mut map = BTreeMap::new_in(allocator());
    for key in 0..63_i32 {
        assert!(map.try_insert(key, key * 3).is_ok());
    }
    for key in 0..16_i32 {
        assert_eq!(map.pop_first(), Some((key, key * 3)));
    }
    for key in 63..80_i32 {
        assert!(map.try_insert(key, key * 3).is_ok());
    }
    assert!(map.try_insert(80, 80 * 3).is_ok());

    assert_eq!(
        map.iter()
            .map(|(key, value)| (*key, *value))
            .collect::<Vec<_>>(),
        (16..=80).map(|key| (key, key * 3)).collect::<Vec<_>>()
    );
}

#[test]
fn contiguous_keys_shift_while_existing_payload_addresses_stay_stable() {
    let capacity = test_leaf_capacity() as i32;
    let mut map = BTreeMap::new_in(allocator());
    for index in 0..capacity - 1 {
        let key = index * 4;
        assert!(map.try_insert(key, key * 7).is_ok());
    }

    let target_key = (capacity / 2) * 4;
    let original_addresses = map
        .iter()
        .find_map(|(key, value)| {
            (*key == target_key)
                .then_some((key as *const i32 as usize, value as *const i32 as usize))
        })
        .expect("target payload must exist");

    assert!(map.try_insert(target_key - 2, (target_key - 2) * 7).is_ok());
    assert_eq!(map.len(), capacity as usize);
    let inserted_addresses = map
        .iter()
        .find_map(|(key, value)| {
            (*key == target_key)
                .then_some((key as *const i32 as usize, value as *const i32 as usize))
        })
        .expect("target payload must remain present");
    assert_eq!(
        inserted_addresses.0,
        original_addresses.0 + size_of::<i32>()
    );
    assert_eq!(inserted_addresses.1, original_addresses.1);
}

#[test]
fn slot_directory_leaf_insert_search_covers_every_gap_for_map_and_set() {
    let capacity = test_leaf_capacity() as i32;
    let mut seed_map = BTreeMap::new_in(allocator());
    let mut seed_map_oracle = OracleMap::new();
    let mut seed_set = BTreeSet::new_in(allocator());
    let mut seed_set_oracle = OracleSet::new();

    for key in 0..capacity {
        assert!(seed_map.try_insert(key * 4, key * 3).is_ok());
        assert!(seed_set.try_insert(key * 4).is_ok());
        seed_map_oracle.insert(key * 4, key * 3);
        seed_set_oracle.insert(key * 4);
    }
    for key in 0..2 {
        assert_eq!(seed_map.pop_first(), Some((key * 4, key * 3)));
        assert_eq!(seed_set.pop_first(), Some(key * 4));
        seed_map_oracle.remove(&(key * 4));
        seed_set_oracle.remove(&(key * 4));
    }

    let last_key = capacity * 4;
    assert!(seed_map.try_insert(last_key, last_key * 3).is_ok());
    assert!(seed_set.try_insert(last_key).is_ok());
    seed_map_oracle.insert(last_key, last_key * 3);
    seed_set_oracle.insert(last_key);
    let base_keys: Vec<i32> = seed_map_oracle.keys().copied().collect();

    for insertion_index in 0..=base_keys.len() {
        if !exercise_gap(insertion_index, base_keys.len()) {
            continue;
        }
        let query = if insertion_index == 0 {
            base_keys[0] - 1
        } else if insertion_index == base_keys.len() {
            base_keys[base_keys.len() - 1] + 1
        } else {
            base_keys[insertion_index - 1] + 1
        };
        let mut map = BTreeMap::new_in(allocator());
        let mut map_oracle = OracleMap::new();
        let mut set = BTreeSet::new_in(allocator());
        let mut set_oracle = OracleSet::new();

        for key in 0..capacity {
            assert!(map.try_insert(key * 4, key * 3).is_ok());
            assert!(set.try_insert(key * 4).is_ok());
            map_oracle.insert(key * 4, key * 3);
            set_oracle.insert(key * 4);
        }
        for key in 0..2 {
            assert_eq!(map.pop_first(), Some((key * 4, key * 3)));
            assert_eq!(set.pop_first(), Some(key * 4));
            map_oracle.remove(&(key * 4));
            set_oracle.remove(&(key * 4));
        }
        assert!(map.try_insert(last_key, last_key * 3).is_ok());
        assert!(set.try_insert(last_key).is_ok());
        map_oracle.insert(last_key, last_key * 3);
        set_oracle.insert(last_key);

        assert!(matches!(
            map.try_insert(query, query * 3),
            Ok(InsertOutcome::Inserted)
        ));
        assert!(matches!(
            set.try_insert(query),
            Ok(SetInsertOutcome::Inserted)
        ));
        map_oracle.insert(query, query * 3);
        set_oracle.insert(query);

        assert!(matches!(
            map.try_insert(query, -query),
            Ok(InsertOutcome::Replaced {
                unused_key,
                old_value,
            }) if unused_key == query && old_value == query * 3
        ));
        assert!(matches!(
            set.try_insert(query),
            Ok(SetInsertOutcome::AlreadyPresent(unused_key)) if unused_key == query
        ));
        map_oracle.insert(query, -query);
        assert_eq!(
            map.iter()
                .map(|(key, value)| (*key, *value))
                .collect::<Vec<_>>(),
            map_oracle.into_iter().collect::<Vec<_>>()
        );
        assert_eq!(
            set.iter().copied().collect::<Vec<_>>(),
            set_oracle.into_iter().collect::<Vec<_>>()
        );
    }
}

#[test]
fn leaf_splits_cover_every_insertion_position() {
    let split_key = first_split_key();
    let entry_count = split_key + 1;
    for missing in 0..entry_count {
        if !exercise_gap(missing as usize, (entry_count - 1) as usize) {
            continue;
        }
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..entry_count {
            if key != missing {
                assert!(map.try_insert(key, key * 7).is_ok());
            }
        }
        assert!(matches!(
            map.try_insert(missing, missing * 7),
            Ok(InsertOutcome::Inserted)
        ));
        assert_eq!(
            map.iter()
                .map(|(key, value)| (*key, *value))
                .collect::<Vec<_>>(),
            (0..entry_count)
                .map(|key| (key, key * 7))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn mixed_insert_remove_and_pop_operations_match_std() {
    let mut map = BTreeMap::new_in(allocator());
    let mut oracle = OracleMap::new();
    let mut state = 0x2a6d_365a_9b3c_17e1_u64;
    for step in 0..if cfg!(miri) { 512 } else { 20_000_i32 } {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let key = ((state >> 24) % 2_048) as i32;
        match state % 5 {
            0 | 1 => {
                let value = step.wrapping_mul(13);
                let previous = oracle.insert(key, value);
                match map.try_insert(key, value) {
                    Ok(InsertOutcome::Inserted) => assert_eq!(previous, None),
                    Ok(InsertOutcome::Replaced { old_value, .. }) => {
                        assert_eq!(Some(old_value), previous);
                    }
                    Err(_) => panic!("bounded mixed workload must fit in the model allocator"),
                }
            }
            2 => assert_eq!(map.remove_entry(&key), oracle.remove_entry(&key)),
            3 => {
                let expected = oracle.pop_first();
                assert_eq!(map.pop_first(), expected);
            }
            _ => {
                let expected = oracle.pop_last();
                assert_eq!(map.pop_last(), expected);
            }
        }
        assert_eq!(map.len(), oracle.len());
        if step % 113 == 0 {
            assert_eq!(
                map.iter()
                    .map(|(key, value)| (*key, *value))
                    .collect::<Vec<_>>(),
                oracle
                    .iter()
                    .map(|(key, value)| (*key, *value))
                    .collect::<Vec<_>>()
            );
        }
    }
    assert_eq!(
        map.iter()
            .map(|(key, value)| (*key, *value))
            .collect::<Vec<_>>(),
        oracle
            .iter()
            .map(|(key, value)| (*key, *value))
            .collect::<Vec<_>>()
    );
}

#[test]
fn map_insert_replace_range_clone_and_mutable_double_ended_iteration_work() {
    let mut map = BTreeMap::new_in(allocator());
    let len = if cfg!(miri) { 257 } else { 2_000 };
    let changed = if cfg!(miri) { 117 } else { 417 };
    for key in 0..len {
        assert!(map.try_insert(key, key * 2).is_ok());
    }
    assert!(matches!(
        map.try_insert(changed, -1),
        Ok(InsertOutcome::Replaced {
            unused_key,
            old_value
        }) if unused_key == changed && old_value == changed * 2
    ));
    assert_eq!(map.get(&changed), Some(&-1));
    if let Some(value) = map.get_mut(&changed) {
        *value = changed * 2;
    }
    {
        let mut iter = map.iter_mut();
        if let Some((_, value)) = iter.next() {
            *value += 100;
        }
        if let Some((_, value)) = iter.next_back() {
            *value += 200;
        }
        for (key, value) in iter {
            *value = *key * 3;
        }
    }
    assert_eq!(map.get(&0), Some(&100));
    assert_eq!(map.get(&(len - 1)), Some(&((len - 1) * 2 + 200)));

    let bounds = (Bound::Excluded(205), Bound::Included(217));
    let mut range = match map.try_range(bounds) {
        Ok(range) => range,
        Err(error) => panic!("valid range rejected: {error:?}"),
    };
    let expected: Vec<i32> = (206..=217).collect();
    assert_eq!(range.next().map(|pair| *pair.0), Some(206));
    assert_eq!(range.next_back().map(|pair| *pair.0), Some(217));
    assert_eq!(
        range.map(|pair| *pair.0).collect::<Vec<_>>(),
        expected[1..expected.len() - 1]
    );
    assert!(matches!(
        map.try_range((Bound::Excluded(5), Bound::Excluded(5))),
        Err(RangeError::InvalidBounds)
    ));
    assert!(matches!(
        map.try_range((Bound::Included(9), Bound::Excluded(4))),
        Err(RangeError::InvalidBounds)
    ));

    let mut clone = match map.try_clone_in(allocator()) {
        Ok(clone) => clone,
        Err(error) => panic!("clone allocation failed: {error:?}"),
    };
    assert_eq!(
        clone
            .iter()
            .map(|(key, value)| (*key, *value))
            .collect::<Vec<_>>(),
        map.iter()
            .map(|(key, value)| (*key, *value))
            .collect::<Vec<_>>()
    );
    for (key, value) in clone.iter() {
        assert_eq!(clone.get(key), Some(value));
    }
    assert!(clone.try_insert(len, len * 2).is_ok());
    assert_eq!(clone.get(&len), Some(&(len * 2)));
}

#[test]
fn set_uses_map_storage_and_returns_duplicate_inputs() {
    let mut set = BTreeSet::new_in(allocator());
    for value in shuffled_keys(2_000) {
        assert!(matches!(
            set.try_insert(value),
            Ok(SetInsertOutcome::Inserted)
        ));
    }
    assert!(matches!(
        set.try_insert(173),
        Ok(SetInsertOutcome::AlreadyPresent(173))
    ));
    assert!(set.contains(&173));
    assert_eq!(set.get(&173), Some(&173));
    assert_eq!(set.pop_first(), Some(0));
    assert_eq!(set.pop_last(), Some(1_999));
    let mut range = match set.try_range(100..=108) {
        Ok(range) => range,
        Err(error) => panic!("valid range rejected: {error:?}"),
    };
    assert_eq!(range.next(), Some(&100));
    assert_eq!(range.next_back(), Some(&108));
    assert_eq!(range.count(), 7);
    assert_eq!(set.take(&173), Some(173));
    assert!(set.remove(&174));
    assert!(!set.remove(&174));
    let clone = match set.try_clone_in(allocator()) {
        Ok(clone) => clone,
        Err(error) => panic!("clone allocation failed: {error:?}"),
    };
    assert_eq!(
        set.iter().copied().collect::<Vec<_>>(),
        clone.iter().copied().collect::<Vec<_>>()
    );
    set.clear();
    assert!(set.is_empty());
}

#[test]
fn iterators_skip_by_leaf_and_clone_shared_cursors() {
    let mut map = BTreeMap::new_in(allocator());
    let mut oracle = OracleMap::new();
    let mut set = BTreeSet::new_in(allocator());
    let len = if cfg!(miri) { 385 } else { 640 };
    for key in 0..len {
        assert!(map.try_insert(key, key * 5).is_ok());
        oracle.insert(key, key * 5);
        assert!(matches!(
            set.try_insert(key),
            Ok(SetInsertOutcome::Inserted)
        ));
    }

    let mut actual = map.iter();
    let mut expected = oracle.iter();
    assert_eq!(actual.nth(191), expected.nth(191));
    assert_eq!(actual.len(), expected.len());
    assert_eq!(actual.next_back(), expected.next_back());
    assert_eq!(actual.nth_back(129), expected.nth_back(129));
    let cloned = actual.clone();
    assert_eq!(
        cloned
            .map(|(key, value)| (*key, *value))
            .collect::<Vec<_>>(),
        expected
            .clone()
            .map(|(key, value)| (*key, *value))
            .collect::<Vec<_>>()
    );
    assert_eq!(actual.count(), expected.count());

    let (front_key, back_key) = {
        let mut mutable = map.iter_mut();
        let (front_key, front_value) = mutable.nth(127).expect("front nth stays in range");
        let front_key = *front_key;
        *front_value += 1_000;
        let (back_key, back_value) = mutable.nth_back(63).expect("back nth stays in range");
        let back_key = *back_key;
        *back_value += 2_000;
        (front_key, back_key)
    };
    assert_eq!(map.get(&front_key), Some(&(front_key * 5 + 1_000)));
    assert_eq!(map.get(&back_key), Some(&(back_key * 5 + 2_000)));

    let mut set_iter = set.iter();
    assert_eq!(set_iter.nth(127), Some(&127));
    assert_eq!(set_iter.nth_back(63), Some(&(len - 64)));
    assert_eq!(set_iter.count(), (len - 192) as usize);

    let mut compact = BTreeMap::new_in(allocator());
    for key in 0..20 {
        assert!(compact.try_insert(key, key).is_ok());
    }
    let mut compact_iter = compact.iter();
    assert_eq!(compact_iter.nth(3).map(|pair| *pair.0), Some(3));
    assert_eq!(compact_iter.next_back().map(|pair| *pair.0), Some(19));
    assert_eq!(compact_iter.nth_back(4).map(|pair| *pair.0), Some(14));
    assert_eq!(compact_iter.nth(5).map(|pair| *pair.0), Some(9));
    assert_eq!(compact_iter.count(), 4);

    let range = match compact.try_range(3..=12) {
        Ok(range) => range,
        Err(error) => panic!("valid range rejected: {error:?}"),
    };
    let mut cloned_range = range.clone();
    assert_eq!(range.count(), 10);
    assert_eq!(cloned_range.next().map(|pair| *pair.0), Some(3));

    let set_range = match set.try_range(30..=40) {
        Ok(range) => range,
        Err(error) => panic!("valid set range rejected: {error:?}"),
    };
    let mut cloned_set_range = set_range.clone();
    assert_eq!(set_range.count(), 11);
    assert_eq!(cloned_set_range.next(), Some(&30));
}

#[test]
fn mutable_iteration_reads_node_fields_while_value_borrows_live() {
    let mut map = BTreeMap::new_in(allocator());
    for key in 0..192 {
        assert!(map.try_insert(key, key * 5).is_ok());
    }

    let borrowed_keys = {
        let mut iter = map.iter_mut();
        let Some((first_key, first_value)) = iter.next() else {
            panic!("the populated map must yield its first entry");
        };
        let Some((middle_key, middle_value)) = iter.nth(62) else {
            panic!("nth must remain within the populated map");
        };
        let Some((last_key, last_value)) = iter.next_back() else {
            panic!("the iterator must retain its back entry");
        };
        *first_value += 100;
        *middle_value += 200;
        *last_value += 300;
        BorrowedEntryKeys {
            first: *first_key,
            middle: *middle_key,
            last: *last_key,
        }
    };

    assert_eq!(borrowed_keys.first, 0);
    assert_eq!(borrowed_keys.middle, 63);
    assert_eq!(borrowed_keys.last, 191);
    assert_eq!(map.get(&0), Some(&100));
    assert_eq!(map.get(&63), Some(&(63 * 5 + 200)));
    assert_eq!(map.get(&191), Some(&(191 * 5 + 300)));
}

#[test]
fn map_and_set_ranges_skip_by_leaf_without_crossing_their_bounds() {
    let mut map = BTreeMap::new_in(allocator());
    let mut set = BTreeSet::new_in(allocator());
    let len = if cfg!(miri) { 161 } else { 640 };
    for key in 0..len {
        assert!(map.try_insert(key, key * 5).is_ok());
        assert!(matches!(
            set.try_insert(key),
            Ok(SetInsertOutcome::Inserted)
        ));
    }

    let mut map_range = match map.try_range(50..=130) {
        Ok(range) => range,
        Err(error) => panic!("valid range rejected: {error:?}"),
    };
    assert_eq!(map_range.nth(13).map(|pair| *pair.0), Some(63));
    assert_eq!(map_range.nth_back(10).map(|pair| *pair.0), Some(120));
    assert_eq!(
        map_range.map(|pair| *pair.0).collect::<Vec<_>>(),
        (64..=119).collect::<Vec<_>>()
    );

    let mut short_map_range = match map.try_range(50..=60) {
        Ok(range) => range,
        Err(error) => panic!("valid range rejected: {error:?}"),
    };
    assert_eq!(short_map_range.nth(11), None);
    let mut short_back_range = match map.try_range(64..=70) {
        Ok(range) => range,
        Err(error) => panic!("valid range rejected: {error:?}"),
    };
    assert_eq!(short_back_range.nth_back(7), None);

    let mut set_range = match set.try_range(50..=130) {
        Ok(range) => range,
        Err(error) => panic!("valid range rejected: {error:?}"),
    };
    assert_eq!(set_range.nth(13), Some(&63));
    assert_eq!(set_range.nth_back(10), Some(&120));
    assert_eq!(set_range.count(), 56);
}

#[test]
fn split_reservation_failures_return_inputs_and_preserve_the_tree() {
    let split_key = first_split_key();
    for failed_request in [2_usize, 3] {
        let request = match NonZeroUsize::new(failed_request) {
            Some(request) => request,
            None => panic!("request number must be non-zero"),
        };
        let mut map = BTreeMap::new_in(FaultInjectingAllocator::new(allocator(), Some(request)));
        for key in 0..split_key {
            assert!(map.try_insert(key, key * 3).is_ok());
        }
        let contents_before = map
            .iter()
            .map(|(key, value)| (*key, *value))
            .collect::<Vec<_>>();
        let blocks_before = inner_stats(map.allocator()).live_blocks();
        let error = match map.try_insert(split_key, split_key * 3) {
            Ok(_) => panic!("selected split reservation should fail"),
            Err(error) => error,
        };
        assert_eq!(error.error(), ReserveError::Alloc(AllocError::exhausted()));
        assert_eq!(error.into_inputs(), (split_key, split_key * 3));
        assert_eq!(
            map.iter()
                .map(|(key, value)| (*key, *value))
                .collect::<Vec<_>>(),
            contents_before
        );
        assert_eq!(inner_stats(map.allocator()).live_blocks(), blocks_before);
    }
}

// This exhaustive append-built fixture remains a native integration test. Miri
// runs a dense fixture below with the same root reservation failure points.
#[cfg(not(miri))]
#[test]
fn cascading_root_split_reservation_failures_preserve_the_tree() {
    let mut baseline = BTreeMap::new_in(CountingAllocator::new());
    let mut trigger_key = None;
    let mut blocks_before_trigger = 0;
    for key in 0..1_000_000_i32 {
        let before = baseline.allocator().live_blocks();
        assert!(baseline.try_insert(key, key * 5).is_ok());
        let after = baseline.allocator().live_blocks();
        if after.saturating_sub(before) >= 4 {
            trigger_key = Some(key);
            blocks_before_trigger = before;
            break;
        }
    }
    let trigger_key = match trigger_key {
        Some(key) => key,
        None => panic!("the workload must force a multi-level root split"),
    };
    let reservation_count = baseline
        .allocator()
        .live_blocks()
        .saturating_sub(blocks_before_trigger);

    for failed_reservation in 1..=reservation_count {
        let fail_on = blocks_before_trigger + failed_reservation;
        let fail_on = NonZeroUsize::new(fail_on).expect("allocation request numbers are non-zero");
        let target_allocator = CountingAllocator::new();
        let fault = FaultInjectingAllocator::new(&target_allocator, Some(fail_on));
        let mut map = BTreeMap::new_in(fault);
        for key in 0..trigger_key {
            assert!(map.try_insert(key, key * 5).is_ok());
        }
        let contents_before = map
            .iter()
            .map(|(key, value)| (*key, *value))
            .collect::<Vec<_>>();
        let blocks_before = target_allocator.live_blocks();
        let error = match map.try_insert(trigger_key, trigger_key * 5) {
            Ok(_) => panic!("selected cascading split reservation must fail"),
            Err(error) => error,
        };
        assert_eq!(error.error(), ReserveError::Alloc(AllocError::exhausted()));
        assert_eq!(error.into_inputs(), (trigger_key, trigger_key * 5));
        assert_eq!(map.len(), contents_before.len());
        assert_eq!(
            map.iter()
                .map(|(key, value)| (*key, *value))
                .collect::<Vec<_>>(),
            contents_before
        );
        assert_eq!(target_allocator.live_blocks(), blocks_before);
    }
}

#[test]
fn dense_cascading_root_split_reservation_failures_preserve_the_tree() {
    // B+ puts a maximum of 63 leaves under one internal node. Filling every
    // leaf in that node makes one append split the leaf and the root.
    let len = (63 * test_leaf_capacity()) as i32;
    let mut slots: Vec<_> = (0..len).map(|key| Some((key, key * 5))).collect();
    let mut map = BTreeMap::try_from_sorted_slots_in(&mut slots, CountingAllocator::new())
        .ok()
        .expect("dense root fixture");
    let before = map.allocator().live_blocks();
    assert_eq!(before, 64);

    // A new leaf, sibling internal node, and new root must all be reserved.
    // Reuse the unchanged old tree after each rejected reserve.
    for fail in 1..=3 {
        map.allocator()
            .reject_in
            .store(fail, AtomicOrdering::Relaxed);
        let err = map
            .try_insert(len, len * 5)
            .expect_err("selected split must fail");
        assert_eq!(err.error(), ReserveError::Alloc(AllocError::exhausted()));
        assert_eq!(err.into_inputs(), (len, len * 5));
        assert_eq!(map.allocator().live_blocks(), before);
        assert_eq!(map.len(), len as usize);
        assert!(
            map.iter()
                .map(|(&k, &v)| (k, v))
                .eq((0..len).map(|k| (k, k * 5)))
        );
    }
    assert!(matches!(
        map.try_insert(len, len * 5),
        Ok(InsertOutcome::Inserted)
    ));
    assert_eq!(map.allocator().live_blocks() - before, 3);
    assert_eq!(map.get(&len), Some(&(len * 5)));
}

struct DropValue;

static VALUE_DROPS: AtomicUsize = AtomicUsize::new(0);

impl Drop for DropValue {
    fn drop(&mut self) {
        VALUE_DROPS.fetch_add(1, AtomicOrdering::Relaxed);
    }
}

struct TrackedDropValue {
    id: usize,
    drops: Arc<Vec<AtomicUsize>>,
}

impl Drop for TrackedDropValue {
    fn drop(&mut self) {
        self.drops[self.id].fetch_add(1, AtomicOrdering::Relaxed);
    }
}

fn tracked_drop_value(id: usize, drops: &Arc<Vec<AtomicUsize>>) -> TrackedDropValue {
    TrackedDropValue {
        id,
        drops: Arc::clone(drops),
    }
}

fn assert_tracked_map_matches(
    map: &BTreeMap<i32, TrackedDropValue, ModelAllocator>,
    oracle: &OracleMap<i32, usize>,
) {
    assert_eq!(
        map.iter()
            .map(|(key, value)| (*key, value.id))
            .collect::<Vec<_>>(),
        oracle
            .iter()
            .map(|(key, id)| (*key, *id))
            .collect::<Vec<_>>()
    );
}

#[test]
fn slot_directory_leaf_entry_moves_preserve_non_copy_values_and_drop_once() {
    let capacity = test_leaf_capacity();
    let entry_count = capacity * 5 / 8;
    let drops = Arc::new(
        (0..capacity * 2 + 8)
            .map(|_| AtomicUsize::new(0))
            .collect::<Vec<_>>(),
    );
    let moved_entry_count = {
        let mut map = BTreeMap::new_in(allocator());
        let mut oracle = OracleMap::new();
        for index in 0..entry_count {
            let key = (index * 2) as i32;
            assert!(matches!(
                map.try_insert(key, tracked_drop_value(index, &drops)),
                Ok(InsertOutcome::Inserted)
            ));
            oracle.insert(key, index);
        }

        let rotations = capacity - entry_count + 1;
        let mut next_id = entry_count;
        for rotation in 0..rotations {
            let (key, value) = map.pop_first().expect("rotated leaf must remain non-empty");
            assert_eq!(key, (rotation * 2) as i32);
            assert_eq!(value.id, rotation);
            drop(value);
            assert_eq!(drops[rotation].load(AtomicOrdering::Relaxed), 1);
            oracle.remove(&key);

            let key = ((entry_count + rotation) * 2) as i32;
            assert!(matches!(
                map.try_insert(key, tracked_drop_value(next_id, &drops)),
                Ok(InsertOutcome::Inserted)
            ));
            oracle.insert(key, next_id);
            next_id += 1;
        }

        let insertion_index = entry_count / 2;
        let inserted_key = ((rotations + insertion_index) * 2 - 1) as i32;
        let inserted_id = next_id;
        assert!(matches!(
            map.try_insert(inserted_key, tracked_drop_value(inserted_id, &drops)),
            Ok(InsertOutcome::Inserted)
        ));
        oracle.insert(inserted_key, inserted_id);
        next_id += 1;
        assert_tracked_map_matches(&map, &oracle);

        let (key, value) = map
            .remove_entry(&inserted_key)
            .expect("inserted entry must remain present");
        assert_eq!(key, inserted_key);
        assert_eq!(value.id, inserted_id);
        drop(value);
        assert_eq!(drops[inserted_id].load(AtomicOrdering::Relaxed), 1);
        oracle.remove(&inserted_key);
        assert_tracked_map_matches(&map, &oracle);
        next_id
    };

    for drop_count in drops.iter().take(moved_entry_count) {
        assert_eq!(drop_count.load(AtomicOrdering::Relaxed), 1);
    }
}

#[test]
fn slot_directory_prefix_entry_moves_preserve_drop_counts() {
    let capacity = test_leaf_capacity();
    let entry_count = capacity * 5 / 8;
    let rotations = capacity - 2;
    let drops = Arc::new(
        (0..entry_count + rotations + 1)
            .map(|_| AtomicUsize::new(0))
            .collect::<Vec<_>>(),
    );
    let moved_entry_count = {
        let mut map = BTreeMap::new_in(allocator());
        let mut oracle = OracleMap::new();
        for index in 0..entry_count {
            let key = (index * 2) as i32;
            assert!(matches!(
                map.try_insert(key, tracked_drop_value(index, &drops)),
                Ok(InsertOutcome::Inserted)
            ));
            oracle.insert(key, index);
        }

        let mut next_id = entry_count;
        for rotation in 0..rotations {
            let (key, value) = map.pop_first().expect("rotated leaf must remain non-empty");
            assert_eq!(key, (rotation * 2) as i32);
            assert_eq!(value.id, rotation);
            drop(value);
            assert_eq!(drops[rotation].load(AtomicOrdering::Relaxed), 1);
            oracle.remove(&key);

            let key = ((entry_count + rotation) * 2) as i32;
            assert!(matches!(
                map.try_insert(key, tracked_drop_value(next_id, &drops)),
                Ok(InsertOutcome::Inserted)
            ));
            oracle.insert(key, next_id);
            next_id += 1;
        }

        let removal_index = 3;
        let removed_key = ((rotations + removal_index) * 2) as i32;
        let (key, value) = map
            .remove_entry(&removed_key)
            .expect("wrapped prefix entry must be present");
        assert_eq!(key, removed_key);
        assert_eq!(value.id, rotations + removal_index);
        drop(value);
        assert_eq!(
            drops[rotations + removal_index].load(AtomicOrdering::Relaxed),
            1
        );
        oracle.remove(&removed_key);

        let inserted_key = removed_key - 1;
        assert!(matches!(
            map.try_insert(inserted_key, tracked_drop_value(next_id, &drops)),
            Ok(InsertOutcome::Inserted)
        ));
        oracle.insert(inserted_key, next_id);
        next_id += 1;
        assert_tracked_map_matches(&map, &oracle);
        next_id
    };

    for drop_count in drops.iter().take(moved_entry_count) {
        assert_eq!(drop_count.load(AtomicOrdering::Relaxed), 1);
    }
}

#[test]
fn slot_directory_leaf_split_moves_non_copy_entries_once() {
    let capacity = test_leaf_capacity();
    let drops = Arc::new(
        (0..capacity + 1)
            .map(|_| AtomicUsize::new(0))
            .collect::<Vec<_>>(),
    );
    {
        let mut map = BTreeMap::new_in(allocator());
        let mut oracle = OracleMap::new();
        for key in (0..capacity).rev() {
            assert!(matches!(
                map.try_insert(key as i32, tracked_drop_value(key, &drops)),
                Ok(InsertOutcome::Inserted)
            ));
            oracle.insert(key as i32, key);
        }

        assert!(matches!(
            map.try_insert(-1, tracked_drop_value(capacity, &drops)),
            Ok(InsertOutcome::Inserted)
        ));
        oracle.insert(-1, capacity);
        assert_tracked_map_matches(&map, &oracle);
    }

    for drop_count in drops.iter() {
        assert_eq!(drop_count.load(AtomicOrdering::Relaxed), 1);
    }
}

#[test]
fn slot_directory_wrapped_leaf_split_moves_non_copy_entries_once_at_every_position() {
    let capacity = test_leaf_capacity();
    let rotations = capacity / 3;
    let total_values = capacity + rotations + 1;

    for insertion_index in 0..=capacity {
        if !exercise_gap(insertion_index, capacity) {
            continue;
        }
        let drops = Arc::new(
            (0..total_values)
                .map(|_| AtomicUsize::new(0))
                .collect::<Vec<_>>(),
        );
        {
            let mut map = BTreeMap::new_in(allocator());
            let mut oracle = OracleMap::new();
            for index in 0..capacity {
                let key = (index * 2) as i32;
                assert!(matches!(
                    map.try_insert(key, tracked_drop_value(index, &drops)),
                    Ok(InsertOutcome::Inserted)
                ));
                oracle.insert(key, index);
            }

            for rotation in 0..rotations {
                let (key, value) = map.pop_first().expect("rotated leaf must remain non-empty");
                assert_eq!(key, (rotation * 2) as i32);
                assert_eq!(value.id, rotation);
                drop(value);
                assert_eq!(drops[rotation].load(AtomicOrdering::Relaxed), 1);
                oracle.remove(&key);
            }

            let mut next_id = capacity;
            for offset in 0..rotations {
                let key = ((capacity + offset) * 2) as i32;
                assert!(matches!(
                    map.try_insert(key, tracked_drop_value(next_id, &drops)),
                    Ok(InsertOutcome::Inserted)
                ));
                oracle.insert(key, next_id);
                next_id += 1;
            }

            assert_eq!(map.len(), capacity);
            assert_eq!(inner_stats(map.allocator()).live_blocks(), Some(1));
            let inserted_key = ((rotations + insertion_index) * 2) as i32 - 1;
            assert!(matches!(
                map.try_insert(inserted_key, tracked_drop_value(next_id, &drops)),
                Ok(InsertOutcome::Inserted)
            ));
            oracle.insert(inserted_key, next_id);
            next_id += 1;

            assert_eq!(next_id, total_values);
            assert_tracked_map_matches(&map, &oracle);
            assert_eq!(inner_stats(map.allocator()).live_blocks(), Some(3));
        }

        for (id, drop_count) in drops.iter().enumerate() {
            assert_eq!(
                drop_count.load(AtomicOrdering::Relaxed),
                1,
                "value {id} must be dropped exactly once for split gap {insertion_index}"
            );
        }
    }
}

#[test]
fn slot_directory_leaf_merge_and_redistribution_moves_entries_once() {
    let capacity = test_leaf_capacity();
    let entry_count = capacity * 5 / 8;
    let rotations = capacity / 8;
    let right_count = capacity - capacity.div_ceil(2) + 1;
    let right_fill = capacity - right_count;
    let drops = Arc::new(
        (0..capacity + rotations + right_fill + 2)
            .map(|_| AtomicUsize::new(0))
            .collect::<Vec<_>>(),
    );
    assert!(size_of::<TrackedDropValue>() >= size_of::<usize>());

    let tracked_entry_count = {
        let mut map = BTreeMap::new_in(allocator());
        let mut oracle = OracleMap::new();
        let mut next_id = 0;
        for index in 0..entry_count {
            let key = (index * 2) as i32;
            assert!(matches!(
                map.try_insert(key, tracked_drop_value(next_id, &drops)),
                Ok(InsertOutcome::Inserted)
            ));
            oracle.insert(key, next_id);
            next_id += 1;
        }

        for rotation in 0..rotations {
            let (key, value) = map.pop_first().expect("rotated leaf must remain non-empty");
            assert_eq!(key, (rotation * 2) as i32);
            assert_eq!(value.id, rotation);
            drop(value);
            assert_eq!(drops[rotation].load(AtomicOrdering::Relaxed), 1);
            oracle.remove(&key);

            let key = ((entry_count + rotation) * 2) as i32;
            assert!(matches!(
                map.try_insert(key, tracked_drop_value(next_id, &drops)),
                Ok(InsertOutcome::Inserted)
            ));
            oracle.insert(key, next_id);
            next_id += 1;
        }

        for key_index in entry_count + rotations..capacity + rotations {
            let key = (key_index * 2) as i32;
            assert!(matches!(
                map.try_insert(key, tracked_drop_value(next_id, &drops)),
                Ok(InsertOutcome::Inserted)
            ));
            oracle.insert(key, next_id);
            next_id += 1;
        }

        let first_split_key = ((capacity + rotations) * 2) as i32;
        assert!(matches!(
            map.try_insert(first_split_key, tracked_drop_value(next_id, &drops)),
            Ok(InsertOutcome::Inserted)
        ));
        oracle.insert(first_split_key, next_id);
        next_id += 1;

        for offset in 0..right_fill {
            let key = ((capacity + rotations + 1 + offset) * 2) as i32;
            assert!(matches!(
                map.try_insert(key, tracked_drop_value(next_id, &drops)),
                Ok(InsertOutcome::Inserted)
            ));
            oracle.insert(key, next_id);
            next_id += 1;
        }

        let second_split_key = ((capacity + rotations + 1 + right_fill) * 2) as i32;
        assert!(matches!(
            map.try_insert(second_split_key, tracked_drop_value(next_id, &drops)),
            Ok(InsertOutcome::Inserted)
        ));
        oracle.insert(second_split_key, next_id);
        next_id += 1;
        assert_tracked_map_matches(&map, &oracle);
        assert_eq!(inner_stats(map.allocator()).live_blocks(), Some(4));

        let (key, value) = map.pop_first().expect("wrapped leaf must remain non-empty");
        assert_eq!(key, (rotations * 2) as i32);
        assert_eq!(value.id, rotations);
        drop(value);
        assert_eq!(drops[rotations].load(AtomicOrdering::Relaxed), 1);
        oracle.remove(&key);
        assert_tracked_map_matches(&map, &oracle);

        for key_index in capacity + rotations..capacity + rotations + 2 {
            let key = (key_index * 2) as i32;
            let (removed_key, value) = map
                .remove_entry(&key)
                .expect("rightmost leaf entry must remain present");
            assert_eq!(removed_key, key);
            let value_id = value.id;
            drop(value);
            assert_eq!(drops[value_id].load(AtomicOrdering::Relaxed), 1);
            oracle.remove(&key);
            assert_tracked_map_matches(&map, &oracle);
        }

        assert_eq!(inner_stats(map.allocator()).live_blocks(), Some(3));
        next_id
    };

    for drop_count in drops.iter().take(tracked_entry_count) {
        assert_eq!(drop_count.load(AtomicOrdering::Relaxed), 1);
    }
}

#[test]
fn zst_values_are_dropped_once_per_logical_entry() {
    VALUE_DROPS.store(0, AtomicOrdering::Relaxed);
    {
        let mut map = BTreeMap::new_in(allocator());
        for key in 0..700 {
            assert!(map.try_insert(key, DropValue).is_ok());
        }
        assert_eq!(VALUE_DROPS.load(AtomicOrdering::Relaxed), 0);
        for key in (0..700).step_by(3) {
            drop(map.remove_entry(&key));
        }
    }
    assert_eq!(VALUE_DROPS.load(AtomicOrdering::Relaxed), 700);
}

struct PanicOrdKey {
    value: i32,
    should_panic: &'static AtomicUsize,
}

impl PartialEq for PanicOrdKey {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl Eq for PanicOrdKey {}

impl PartialOrd for PanicOrdKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PanicOrdKey {
    fn cmp(&self, other: &Self) -> Ordering {
        if self.should_panic.load(AtomicOrdering::Relaxed) != 0 {
            panic!("injected comparison panic");
        }
        self.value.cmp(&other.value)
    }
}

static PANIC_COMPARISON: AtomicUsize = AtomicUsize::new(0);

#[test]
fn comparison_panic_does_not_change_the_tree() {
    PANIC_COMPARISON.store(0, AtomicOrdering::Relaxed);
    let mut map = BTreeMap::new_in(allocator());
    for value in 0..80 {
        assert!(
            map.try_insert(
                PanicOrdKey {
                    value,
                    should_panic: &PANIC_COMPARISON,
                },
                value,
            )
            .is_ok()
        );
    }
    let before = map.iter().map(|(key, _)| key.value).collect::<Vec<_>>();
    PANIC_COMPARISON.store(1, AtomicOrdering::Relaxed);
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _ = map.try_insert(
            PanicOrdKey {
                value: 100,
                should_panic: &PANIC_COMPARISON,
            },
            100,
        );
    }));
    PANIC_COMPARISON.store(0, AtomicOrdering::Relaxed);
    assert!(result.is_err());
    assert_eq!(
        map.iter().map(|(key, _)| key.value).collect::<Vec<_>>(),
        before
    );
}

#[test]
fn removing_a_separator_preserves_ownership_across_comparison_panic_and_merge() {
    static PANIC: AtomicUsize = AtomicUsize::new(0);
    let key = |value| PanicOrdKey {
        value,
        should_panic: &PANIC,
    };
    let capacity = test_leaf_capacity();
    let first = (capacity / 2) as i32;
    let drops = Arc::new(
        (0..=capacity)
            .map(|_| AtomicUsize::new(0))
            .collect::<Vec<_>>(),
    );
    let mut map = BTreeMap::new_in(allocator());
    for id in 0..=capacity {
        assert!(
            map.try_insert(key(id as i32), tracked_drop_value(id, &drops))
                .is_ok()
        );
    }
    let before = inner_stats(map.allocator());
    assert_eq!(before.live_blocks(), Some(3));
    PANIC.store(1, AtomicOrdering::Relaxed);
    let result = catch_unwind(AssertUnwindSafe(|| map.remove_entry(&key(first))));
    PANIC.store(0, AtomicOrdering::Relaxed);
    assert!(result.is_err());
    assert_eq!(map.len(), capacity + 1);
    assert!(drops.iter().all(|n| n.load(AtomicOrdering::Relaxed) == 0));

    let (removed, value) = map.remove_entry(&key(first)).expect("right minimum");
    assert_eq!(removed.value, first);
    assert_eq!(value.id, first as usize);
    assert_eq!(inner_stats(map.allocator()), before);
    assert_eq!(
        map.get(&key(first + 1)).map(|v| v.id),
        Some(first as usize + 1)
    );
    assert!(map.remove(&key(first + 1)).is_some());
    assert_eq!(inner_stats(map.allocator()).live_blocks(), Some(1));
    map.clear();
    // The model only retires allocations released with their exact original request.
    assert_eq!(inner_stats(map.allocator()).live_blocks(), Some(0));
    assert_eq!(drops[value.id].load(AtomicOrdering::Relaxed), 0);
    drop(value);
    assert!(drops.iter().all(|n| n.load(AtomicOrdering::Relaxed) == 1));
}

#[test]
fn cloned_map_preserves_tree_order_without_comparing_keys() {
    struct CountedKey(i32, &'static AtomicUsize);

    impl PartialEq for CountedKey {
        fn eq(&self, other: &Self) -> bool {
            self.cmp(other) == Ordering::Equal
        }
    }

    impl Eq for CountedKey {}

    impl PartialOrd for CountedKey {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    impl Ord for CountedKey {
        fn cmp(&self, other: &Self) -> Ordering {
            self.1.fetch_add(1, AtomicOrdering::Relaxed);
            self.0.cmp(&other.0)
        }
    }

    impl Clone for CountedKey {
        fn clone(&self) -> Self {
            Self(self.0, self.1)
        }
    }

    static COMPARISONS: AtomicUsize = AtomicUsize::new(0);
    let mut map = BTreeMap::new_in(allocator());
    for key in 0..if cfg!(miri) { 193 } else { 6_000 } {
        assert!(map.try_insert(CountedKey(key, &COMPARISONS), key).is_ok());
    }
    COMPARISONS.store(0, AtomicOrdering::Relaxed);
    let clone = match map.try_clone_in(allocator()) {
        Ok(clone) => clone,
        Err(error) => panic!("clone allocation failed: {error:?}"),
    };
    assert_eq!(COMPARISONS.load(AtomicOrdering::Relaxed), 0);
    assert_eq!(clone.len(), map.len());
    assert_eq!(
        clone
            .iter()
            .map(|(key, value)| (key.0, *value))
            .collect::<Vec<_>>(),
        map.iter()
            .map(|(key, value)| (key.0, *value))
            .collect::<Vec<_>>()
    );
    for (key, value) in clone.iter() {
        assert_eq!(clone.get(key), Some(value));
    }
}

#[test]
fn clone_allocation_failure_releases_partial_target_tree() {
    let mut source = BTreeMap::new_in(allocator());
    let len = if cfg!(miri) { 65 } else { 256 };
    for key in 0..len {
        assert!(source.try_insert(key, key * 3).is_ok());
    }

    let measuring_allocator = allocator();
    let measuring_fault = FaultInjectingAllocator::new(&measuring_allocator, None);
    let clone = match source.try_clone_in(measuring_fault) {
        Ok(clone) => clone,
        Err(error) => panic!("baseline clone allocation failed: {error:?}"),
    };
    let allocation_count = clone.allocator().requests_seen();
    assert!(allocation_count > 0);
    drop(clone);
    assert_eq!(inner_stats(&measuring_allocator).live_blocks(), Some(0));

    for failed_request in 1..=allocation_count {
        let target_allocator = allocator();
        let fail_on = NonZeroUsize::new(failed_request);
        let fault = FaultInjectingAllocator::new(&target_allocator, fail_on);
        let error = match source.try_clone_in(fault) {
            Ok(_) => panic!("clone allocation {failed_request} must fail"),
            Err(error) => error,
        };
        assert_eq!(error, ReserveError::Alloc(AllocError::exhausted()));
        assert_eq!(source.len(), len as usize);
        assert_eq!(
            source
                .iter()
                .map(|(key, value)| (*key, *value))
                .collect::<Vec<_>>(),
            (0..len).map(|key| (key, key * 3)).collect::<Vec<_>>()
        );
        assert_eq!(inner_stats(&target_allocator).live_blocks(), Some(0));
    }
}

static PANIC_CLONE: AtomicBool = AtomicBool::new(false);

#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct PanicCloneKey(i32);

impl Clone for PanicCloneKey {
    fn clone(&self) -> Self {
        assert!(
            !PANIC_CLONE.load(AtomicOrdering::Relaxed),
            "injected clone panic"
        );
        Self(self.0)
    }
}

#[test]
fn clone_panic_cleans_partial_target_tree_and_preserves_source() {
    let mut source = BTreeMap::new_in(allocator());
    let len = if cfg!(miri) { 65 } else { 256 };
    for key in 0..len {
        assert!(source.try_insert(PanicCloneKey(key), key * 2).is_ok());
    }
    let target_allocator = allocator();
    PANIC_CLONE.store(true, AtomicOrdering::Relaxed);
    let result = catch_unwind(AssertUnwindSafe(|| source.try_clone_in(&target_allocator)));
    PANIC_CLONE.store(false, AtomicOrdering::Relaxed);
    assert!(result.is_err());
    assert_eq!(source.len(), len as usize);
    assert_eq!(
        source.iter().next().map(|(key, value)| (key.0, *value)),
        Some((0, 0))
    );
    assert_eq!(inner_stats(&target_allocator).live_blocks(), Some(0));
}

static CLONED_KEY_COUNT: AtomicUsize = AtomicUsize::new(0);
static DROPPED_CLONED_KEY_COUNT: AtomicUsize = AtomicUsize::new(0);
static VALUE_CLONE_COUNT: AtomicUsize = AtomicUsize::new(0);
static PANIC_VALUE_CLONE_AT: AtomicUsize = AtomicUsize::new(0);

#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct TrackedCloneKey(i32);

impl Clone for TrackedCloneKey {
    fn clone(&self) -> Self {
        CLONED_KEY_COUNT.fetch_add(1, AtomicOrdering::Relaxed);
        Self(self.0)
    }
}

impl Drop for TrackedCloneKey {
    fn drop(&mut self) {
        DROPPED_CLONED_KEY_COUNT.fetch_add(1, AtomicOrdering::Relaxed);
    }
}

struct PanicValueClone(i32);

impl Clone for PanicValueClone {
    fn clone(&self) -> Self {
        let attempt = VALUE_CLONE_COUNT.fetch_add(1, AtomicOrdering::Relaxed) + 1;
        if attempt == PANIC_VALUE_CLONE_AT.load(AtomicOrdering::Relaxed) {
            panic!("injected value clone panic");
        }
        Self(self.0)
    }
}

#[test]
fn value_clone_panic_drops_the_key_cloned_for_its_incomplete_pair() {
    CLONED_KEY_COUNT.store(0, AtomicOrdering::Relaxed);
    DROPPED_CLONED_KEY_COUNT.store(0, AtomicOrdering::Relaxed);
    VALUE_CLONE_COUNT.store(0, AtomicOrdering::Relaxed);
    PANIC_VALUE_CLONE_AT.store(3, AtomicOrdering::Relaxed);

    let mut source = BTreeMap::new_in(allocator());
    for key in 0..20 {
        assert!(
            source
                .try_insert(TrackedCloneKey(key), PanicValueClone(key))
                .is_ok()
        );
    }
    let target_allocator = allocator();
    let result = catch_unwind(AssertUnwindSafe(|| source.try_clone_in(&target_allocator)));
    PANIC_VALUE_CLONE_AT.store(0, AtomicOrdering::Relaxed);

    assert!(result.is_err());
    assert_eq!(CLONED_KEY_COUNT.load(AtomicOrdering::Relaxed), 3);
    assert_eq!(
        DROPPED_CLONED_KEY_COUNT.load(AtomicOrdering::Relaxed),
        CLONED_KEY_COUNT.load(AtomicOrdering::Relaxed)
    );
    assert_eq!(source.len(), 20);
    assert_eq!(inner_stats(&target_allocator).live_blocks(), Some(0));
}

#[repr(align(256))]
#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct AlignedKey(u32);

#[repr(align(128))]
#[derive(Clone)]
struct AlignedValue(u8);

#[test]
fn over_aligned_keys_and_values_use_matching_node_layouts() {
    let mut map = BTreeMap::new_in(allocator());
    for key in 0..96 {
        assert!(
            map.try_insert(AlignedKey(key), AlignedValue((key % 251) as u8))
                .is_ok()
        );
    }
    assert_eq!(map.get(&AlignedKey(57)).map(|value| value.0), Some(57));
    assert_eq!(map.iter().count(), 96);
    map.clear();
    assert!(map.is_empty());
}

static PANIC_DROP: AtomicBool = AtomicBool::new(false);
static PANIC_DROP_COUNT: AtomicUsize = AtomicUsize::new(0);

struct PanicDropValue(usize);

impl Drop for PanicDropValue {
    fn drop(&mut self) {
        PANIC_DROP_COUNT.fetch_add(1, AtomicOrdering::Relaxed);
        if self.0 == 37 && PANIC_DROP.load(AtomicOrdering::Relaxed) {
            panic!("injected value destructor panic");
        }
    }
}

#[test]
fn destructor_panic_leaves_the_map_empty_without_repeating_the_panicking_drop() {
    PANIC_DROP.store(false, AtomicOrdering::Relaxed);
    PANIC_DROP_COUNT.store(0, AtomicOrdering::Relaxed);
    let mut map = BTreeMap::new_in(CountingAllocator::new());
    for key in 0..256 {
        assert!(map.try_insert(key, PanicDropValue(key)).is_ok());
    }
    PANIC_DROP.store(true, AtomicOrdering::Relaxed);
    let result = catch_unwind(AssertUnwindSafe(|| map.clear()));
    PANIC_DROP.store(false, AtomicOrdering::Relaxed);
    assert!(result.is_err());
    assert!(map.is_empty());
    assert_eq!(map.allocator().live_blocks(), 0);
    let drops_after_panic = PANIC_DROP_COUNT.load(AtomicOrdering::Relaxed);
    drop(map);
    assert_eq!(
        PANIC_DROP_COUNT.load(AtomicOrdering::Relaxed),
        drops_after_panic
    );
}

#[test]
fn range_bounds_accept_borrowed_queries() {
    let mut map = BTreeMap::new_in(allocator());
    for key in ["cedar", "birch", "ash", "maple", "elm"] {
        assert!(map.try_insert(key.to_string(), key.len()).is_ok());
    }
    let values = match map.try_range::<str, _>((Bound::Included("b"), Bound::Included("f"))) {
        Ok(range) => range.map(|(key, _)| key.as_str()).collect::<Vec<_>>(),
        Err(error) => panic!("valid borrowed range rejected: {error:?}"),
    };
    assert_eq!(values, ["birch", "cedar", "elm"]);
}

#[test]
fn single_leaf_range_reports_an_exact_size_hint() {
    let mut map = BTreeMap::new_in(allocator());
    let capacity = test_leaf_capacity() as i32;
    for key in 0..capacity * 2 {
        assert!(map.try_insert(key, key * 2).is_ok());
    }

    let mut local = match map.try_range(3..=7) {
        Ok(range) => range,
        Err(error) => panic!("valid single-leaf range rejected: {error:?}"),
    };
    assert_eq!(local.size_hint(), (5, Some(5)));
    assert_eq!(local.next().map(|pair| *pair.0), Some(3));
    assert_eq!(local.size_hint(), (4, Some(4)));

    let cross_leaf = match map.try_range(0..=capacity * 2 - 1) {
        Ok(range) => range,
        Err(error) => panic!("valid multi-leaf range rejected: {error:?}"),
    };
    let (cross_leaf_lower, cross_leaf_upper) = cross_leaf.size_hint();
    assert!(cross_leaf_lower >= capacity as usize);
    assert_eq!(cross_leaf_upper, None);

    let adjacent_leaves = match map.try_range(0..=capacity - 1) {
        Ok(range) => range,
        Err(error) => panic!("valid adjacent-leaf range rejected: {error:?}"),
    };
    assert_eq!(
        adjacent_leaves.size_hint(),
        (capacity as usize, Some(capacity as usize))
    );

    let empty = match map.try_range(capacity * 2..=capacity * 3) {
        Ok(range) => range,
        Err(error) => panic!("valid empty range rejected: {error:?}"),
    };
    assert_eq!(empty.size_hint(), (0, Some(0)));
}

fn bounds_are_valid(start: &Bound<i32>, end: &Bound<i32>) -> bool {
    let start_key = match start {
        Bound::Included(key) | Bound::Excluded(key) => Some(key),
        Bound::Unbounded => None,
    };
    let end_key = match end {
        Bound::Included(key) | Bound::Excluded(key) => Some(key),
        Bound::Unbounded => None,
    };
    match (start_key, end_key) {
        (Some(start_key), Some(end_key)) => {
            start_key < end_key
                || (start_key == end_key
                    && !(matches!(start, Bound::Excluded(_)) && matches!(end, Bound::Excluded(_))))
        }
        _ => true,
    }
}

#[test]
fn range_boundary_matrix_matches_std_and_double_ended_ranges_meet_once() {
    let mut map = BTreeMap::new_in(allocator());
    let mut set = BTreeSet::new_in(allocator());
    let mut oracle = OracleMap::new();
    for key in 0..256 {
        assert!(map.try_insert(key, key * 11).is_ok());
        assert!(matches!(
            set.try_insert(key),
            Ok(SetInsertOutcome::Inserted)
        ));
        oracle.insert(key, key * 11);
    }

    let bounds = [
        Bound::Unbounded,
        Bound::Included(-1),
        Bound::Excluded(-1),
        Bound::Included(0),
        Bound::Excluded(0),
        Bound::Included(63),
        Bound::Excluded(63),
        Bound::Included(64),
        Bound::Excluded(64),
        Bound::Included(127),
        Bound::Excluded(127),
        Bound::Included(128),
        Bound::Excluded(128),
        Bound::Included(255),
        Bound::Excluded(255),
        Bound::Included(256),
        Bound::Excluded(256),
    ];

    for start in &bounds {
        for end in &bounds {
            let valid = bounds_are_valid(start, end);
            let owned_bounds = (*start, *end);
            if valid {
                let expected_map = oracle
                    .range(owned_bounds)
                    .map(|(key, value)| (*key, *value))
                    .collect::<Vec<_>>();
                let expected_set = expected_map.iter().map(|(key, _)| *key).collect::<Vec<_>>();
                let actual_map = match map.try_range(owned_bounds) {
                    Ok(range) => range.map(|(key, value)| (*key, *value)).collect::<Vec<_>>(),
                    Err(error) => panic!("valid map bounds were rejected: {error:?}"),
                };
                let actual_set = match set.try_range(owned_bounds) {
                    Ok(range) => range.copied().collect::<Vec<_>>(),
                    Err(error) => panic!("valid set bounds were rejected: {error:?}"),
                };
                assert_eq!(actual_map, expected_map);
                assert_eq!(actual_set, expected_set);
            } else {
                assert_eq!(
                    map.try_range(owned_bounds).err(),
                    Some(RangeError::InvalidBounds)
                );
                assert_eq!(
                    set.try_range(owned_bounds).err(),
                    Some(RangeError::InvalidBounds)
                );
            }
        }
    }

    let mut meeting = match map.try_range(61..=69) {
        Ok(range) => range,
        Err(error) => panic!("valid meeting range was rejected: {error:?}"),
    };
    assert_eq!(meeting.nth(1).map(|entry| *entry.0), Some(62));
    assert_eq!(meeting.next_back().map(|entry| *entry.0), Some(69));
    assert_eq!(meeting.next_back().map(|entry| *entry.0), Some(68));
    assert_eq!(meeting.next().map(|entry| *entry.0), Some(63));
    assert_eq!(meeting.next_back().map(|entry| *entry.0), Some(67));
    assert_eq!(meeting.next().map(|entry| *entry.0), Some(64));
    assert_eq!(meeting.next_back().map(|entry| *entry.0), Some(66));
    assert_eq!(meeting.next().map(|entry| *entry.0), Some(65));
    assert_eq!(meeting.next(), None);
    assert_eq!(meeting.next_back(), None);
}

#[test]
fn borrowed_ranges_resolve_sparse_leaf_edges_and_empty_gaps_in_both_directions() {
    let mut map = BTreeMap::new_in(CountingAllocator::new());
    let mut set = BTreeSet::new_in(CountingAllocator::new());
    let mut oracle = OracleMap::new();
    // Even keys leave a hole on either side of each separator. Grow a second
    // internal level, including the edge between its first two child subtrees.
    for key in (2..=4_162).step_by(2) {
        let text = format!("{key:05}");
        map.try_insert(text.clone(), key).expect("map setup");
        set.try_insert(text.clone()).expect("set setup");
        oracle.insert(text, key);
    }
    let mut bounds = vec![Bound::Unbounded];
    for key in [
        0, 2, 63, 64, 65, 66, 67, 128, 129, 130, 2048, 2049, 2050, 4162, 4163,
    ] {
        bounds.extend([Bound::Included(key), Bound::Excluded(key)]);
    }
    // Exercise an actual internal-subtree seam and leaf seams under Miri,
    // but don't re-scan every suffix and prefix for the 31 × 31 native matrix.
    let narrow: &[(Bound<i32>, Bound<i32>)] = &[
        (Bound::Unbounded, Bound::Included(2)),
        (Bound::Included(63), Bound::Excluded(67)),
        (Bound::Excluded(64), Bound::Included(130)),
        (Bound::Included(2047), Bound::Included(2050)),
        (Bound::Excluded(2048), Bound::Excluded(2050)),
        (Bound::Included(2049), Bound::Included(2049)),
        (Bound::Excluded(2049), Bound::Excluded(2049)),
        (Bound::Included(2050), Bound::Included(2048)),
        (Bound::Included(4159), Bound::Unbounded),
        (Bound::Included(4163), Bound::Unbounded),
    ];
    let full = bounds
        .iter()
        .copied()
        .flat_map(|start| bounds.iter().copied().map(move |end| (start, end)));
    for (start, end) in narrow
        .iter()
        .copied()
        .filter(|_| cfg!(miri))
        .chain(full.filter(|_| !cfg!(miri)))
    {
        let lower = start.map(|key| format!("{key:05}"));
        let upper = end.map(|key| format!("{key:05}"));
        let pair = (
            lower.as_ref().map(String::as_str),
            upper.as_ref().map(String::as_str),
        );
        if !bounds_are_valid(&start, &end) {
            assert_eq!(
                map.try_range::<str, _>(pair).err(),
                Some(RangeError::InvalidBounds)
            );
            assert_eq!(
                map.try_range_mut::<str, _>(pair).err(),
                Some(RangeError::InvalidBounds)
            );
            assert_eq!(
                set.try_range::<str, _>(pair).err(),
                Some(RangeError::InvalidBounds)
            );
            continue;
        }
        let mut expected = oracle.range::<str, _>(pair);
        assert!(
            map.try_range::<str, _>(pair)
                .expect("valid map")
                .eq(expected.clone())
        );
        assert!(
            set.try_range::<str, _>(pair)
                .expect("valid set")
                .rev()
                .eq(expected.clone().rev().map(|(k, _)| k))
        );
        let mut actual = map
            .try_range_mut::<str, _>(pair)
            .expect("valid mutable map");
        while let Some((k, v)) = expected.next() {
            assert_eq!(
                actual.next().map(|(key, value)| (key, &*value)),
                Some((k, v))
            );
            if let Some((k, v)) = expected.next_back() {
                assert_eq!(
                    actual.next_back().map(|(key, value)| (key, &*value)),
                    Some((k, v))
                );
            }
        }
        assert_eq!(actual.size_hint(), (0, Some(0)));
        assert!(actual.next_back().is_none());
        assert!(actual.next().is_none());
        assert!(actual.nth_back(1).is_none());
    }
}

#[test]
fn set_range_forwards_length_hints_count_and_last() {
    let mut set = BTreeSet::new_in(allocator());
    let capacity = test_leaf_capacity() as i32;
    for key in 0..capacity * 2 {
        assert!(matches!(
            set.try_insert(key),
            Ok(SetInsertOutcome::Inserted)
        ));
    }

    let adjacent = match set.try_range(0..=capacity - 1) {
        Ok(range) => range,
        Err(error) => panic!("valid adjacent-leaf set range rejected: {error:?}"),
    };
    assert_eq!(
        adjacent.size_hint(),
        (capacity as usize, Some(capacity as usize))
    );
    assert_eq!(adjacent.last(), Some(&(capacity - 1)));

    let wide = match set.try_range(0..=capacity * 2 - 1) {
        Ok(range) => range,
        Err(error) => panic!("valid multi-leaf set range rejected: {error:?}"),
    };
    let (wide_lower, wide_upper) = wide.size_hint();
    assert!(wide_lower >= capacity as usize);
    assert!(wide_lower <= capacity as usize * 2);
    assert_eq!(wide_upper, None);
    assert_eq!(wide.count(), capacity as usize * 2);
}

#[test]
fn mutable_ranges_and_value_projections_cover_their_entries_once() {
    let mut map = BTreeMap::new_in(allocator());
    let capacity = test_leaf_capacity() as i32;
    for key in 0..capacity * 2 {
        assert!(map.try_insert(key, key * 10).is_ok());
    }
    let invalid_start = 10;
    let invalid_end = 9;
    assert_eq!(
        map.try_range_mut((
            Bound::Included(&invalid_start),
            Bound::Included(&invalid_end),
        ))
        .err(),
        Some(RangeError::InvalidBounds)
    );

    let start = capacity / 2;
    let end = start + capacity - 1;
    let changed_keys = {
        let mut range = match map.try_range_mut(start..=end) {
            Ok(range) => range,
            Err(error) => panic!("valid mutable range rejected: {error:?}"),
        };
        assert_eq!(
            range.size_hint(),
            (capacity as usize, Some(capacity as usize))
        );
        let Some((first_key, first_value)) = range.next() else {
            panic!("mutable range must yield its first entry");
        };
        let Some((last_key, last_value)) = range.next_back() else {
            panic!("mutable range must yield its last entry");
        };
        let Some((middle_key, middle_value)) = range.nth(2) else {
            panic!("mutable range nth must stay within its bounds");
        };
        let Some((back_key, back_value)) = range.nth_back(2) else {
            panic!("mutable range nth_back must stay within its bounds");
        };
        assert_eq!(*first_key, start);
        assert_eq!(*last_key, end);
        assert_eq!(*middle_key, start + 3);
        assert_eq!(*back_key, end - 3);
        *first_value += 1_000;
        *last_value += 2_000;
        *middle_value += 3_000;
        *back_value += 4_000;
        MutableRangeKeys {
            first: *first_key,
            last: *last_key,
            middle: *middle_key,
            back: *back_key,
        }
    };
    assert_eq!(changed_keys.first, start);
    assert_eq!(changed_keys.last, end);
    assert_eq!(changed_keys.middle, start + 3);
    assert_eq!(changed_keys.back, end - 3);
    assert_eq!(map.get(&start), Some(&(start * 10 + 1_000)));
    assert_eq!(map.get(&end), Some(&(end * 10 + 2_000)));
    assert_eq!(map.get(&(start + 3)), Some(&((start + 3) * 10 + 3_000)));
    assert_eq!(map.get(&(end - 3)), Some(&((end - 3) * 10 + 4_000)));

    assert_eq!(map.keys().copied().take(3).collect::<Vec<_>>(), [0, 1, 2]);
    assert_eq!(map.values().copied().last(), Some((capacity * 2 - 1) * 10));
    for value in map.values_mut().take(3) {
        *value += 5;
    }
    assert_eq!(map.get(&0), Some(&5));
    assert_eq!(map.get(&1), Some(&15));
    assert_eq!(map.get(&2), Some(&25));
}

#[test]
fn consuming_map_and_set_iterators_release_unconsumed_nodes() {
    let map_allocator = SharedCountingAllocator {
        inner: Arc::new(CountingAllocator::new()),
    };
    let map_observer = map_allocator.clone();
    let mut map = BTreeMap::new_in(map_allocator);
    for key in 0..512 {
        assert!(map.try_insert(key, key * 2).is_ok());
    }

    let mut entries = map.into_iter();
    assert_eq!(entries.size_hint(), (512, Some(512)));
    assert_eq!(entries.next(), Some((0, 0)));
    assert_eq!(entries.next_back(), Some((511, 1_022)));
    assert_eq!(entries.nth(3), Some((4, 8)));
    assert_eq!(entries.nth_back(2), Some((508, 1_016)));
    drop(entries);
    assert_eq!(map_observer.inner.live_blocks(), 0);

    let mut set = BTreeSet::new_in(allocator());
    for key in 0..8 {
        assert!(matches!(
            set.try_insert(key),
            Ok(SetInsertOutcome::Inserted)
        ));
    }
    let values = set.into_iter().collect::<Vec<_>>();
    assert_eq!(values, (0..8).collect::<Vec<_>>());
}

#[test]
fn empty_range_does_not_require_stored_key_comparisons() {
    let allocator = allocator();
    let empty = BTreeMap::<String, (), _>::new_in(allocator);
    assert_eq!(
        empty
            .try_range::<str, _>((Bound::Included("a"), Bound::Included("z")))
            .map(|range| range.count()),
        Ok(0)
    );
}

static RANGE_COMPARISONS: AtomicUsize = AtomicUsize::new(0);

struct RangeKey(i32);

impl PartialEq for RangeKey {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for RangeKey {}

impl PartialOrd for RangeKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RangeKey {
    fn cmp(&self, other: &Self) -> Ordering {
        RANGE_COMPARISONS.fetch_add(1, AtomicOrdering::Relaxed);
        self.0.cmp(&other.0)
    }
}

#[test]
fn multi_leaf_range_interleaves_ends_without_comparing_during_iteration() {
    RANGE_COMPARISONS.store(0, AtomicOrdering::Relaxed);
    let mut map = BTreeMap::new_in(allocator());
    for key in 0..512 {
        assert!(map.try_insert(RangeKey(key), key).is_ok());
    }

    let start = RangeKey(27);
    let end = RangeKey(219);
    let mut range = match map.try_range((Bound::Included(&start), Bound::Excluded(&end))) {
        Ok(range) => range,
        Err(error) => panic!("valid multi-leaf range rejected: {error:?}"),
    };
    RANGE_COMPARISONS.store(0, AtomicOrdering::Relaxed);

    let mut front = 27;
    let mut back = 218;
    while front <= back {
        let Some((key, _)) = range.next() else {
            panic!("range ended before its front cursor");
        };
        assert_eq!(key.0, front);
        front += 1;
        if front <= back {
            let Some((key, _)) = range.next_back() else {
                panic!("range ended before its back cursor");
            };
            assert_eq!(key.0, back);
            back -= 1;
        }
    }
    assert!(range.next().is_none());
    assert!(range.next_back().is_none());
    assert_eq!(RANGE_COMPARISONS.load(AtomicOrdering::Relaxed), 0);
}
