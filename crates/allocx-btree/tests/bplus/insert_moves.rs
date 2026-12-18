use std::{
    collections::BTreeMap as OracleMap,
    sync::atomic::{AtomicUsize, Ordering},
};

use allocx_btree::{BTreeMap, InsertOutcome};
use allocx_testkit::{ModelAllocator, ModelConfig};

static VALUE_DROPS: [AtomicUsize; 512] = [const { AtomicUsize::new(0) }; 512];

#[repr(transparent)]
struct CountedWord(u32);

impl Drop for CountedWord {
    fn drop(&mut self) {
        VALUE_DROPS[self.0 as usize].fetch_add(1, Ordering::Relaxed);
    }
}

fn allocator() -> ModelAllocator {
    match ModelAllocator::new(ModelConfig {
        region_bytes: 2_000_000,
        max_alignment: 256,
        max_metadata_records: 128,
    }) {
        Ok(allocator) => allocator,
        Err(error) => panic!("model allocator setup failed: {error}"),
    }
}

fn leaf_capacity() -> usize {
    64
}

fn exercise_wrapped_insert(insertion_index: usize, rotations: usize, id_start: usize) -> usize {
    let capacity = leaf_capacity();
    let mut map = BTreeMap::new_in(allocator());
    let mut oracle = OracleMap::new();
    let mut next_id = id_start;

    for key in 0..capacity {
        let id = next_id;
        assert!(matches!(
            map.try_insert((key * 2) as u32, CountedWord(id as u32)),
            Ok(InsertOutcome::Inserted)
        ));
        oracle.insert((key * 2) as u32, id as u32);
        next_id += 1;
    }

    for rotation in 0..rotations {
        let (key, value) = map.pop_first().expect("the leaf must remain non-empty");
        assert_eq!(key, (rotation * 2) as u32);
        oracle.remove(&key);
        let id = value.0 as usize;
        drop(value);
        assert_eq!(VALUE_DROPS[id].load(Ordering::Relaxed), 1);
    }

    for offset in 0..rotations - 1 {
        let id = next_id;
        let key = (capacity * 2 + offset * 2) as u32;
        assert!(matches!(
            map.try_insert(key, CountedWord(id as u32)),
            Ok(InsertOutcome::Inserted)
        ));
        oracle.insert(key, id as u32);
        next_id += 1;
    }

    assert_eq!(map.len(), capacity - 1);
    let keys: Vec<u32> = oracle.keys().copied().collect();
    let key = keys[insertion_index - 1] + 1;
    let inserted_id = next_id;
    assert!(matches!(
        map.try_insert(key, CountedWord(inserted_id as u32)),
        Ok(InsertOutcome::Inserted)
    ));
    oracle.insert(key, inserted_id as u32);
    assert_eq!(
        map.iter()
            .map(|(key, value)| (*key, value.0))
            .collect::<Vec<_>>(),
        oracle.into_iter().collect::<Vec<_>>()
    );

    drop(map);
    next_id + 1 - id_start
}

#[test]
fn wrapped_payload_slots_survive_key_shifts_and_drop_once() {
    for drop_count in &VALUE_DROPS {
        drop_count.store(0, Ordering::Relaxed);
    }

    let capacity = leaf_capacity();
    let prefix_index = capacity / 3;
    let suffix_index = capacity - 4;
    let rotations = [capacity - 3, 2];
    let first_value_count = exercise_wrapped_insert(prefix_index, rotations[0], 0);
    let total_value_count =
        first_value_count + exercise_wrapped_insert(suffix_index, rotations[1], first_value_count);

    for (id, drop_count) in VALUE_DROPS.iter().enumerate().take(total_value_count) {
        assert_eq!(
            drop_count.load(Ordering::Relaxed),
            1,
            "value {id} must be dropped exactly once"
        );
    }
}
