use std::collections::BTreeMap;

use allocx_index::{Columns, Directory, Fork, Radix};

#[test]
fn sparse_high_bits_and_recycled_leaves_match_both_models() {
    let mut columns = Columns {
        keys: &mut [0; 32],
        forks: &mut [Fork::default(); 32],
        leaves_free: &mut [0; 32],
        forks_free: &mut [0; 32],
    };
    let mut tree = Directory::initialize(&mut columns).expect("equal columns");
    let mut legacy = Radix::<32>::empty();
    let mut expected = BTreeMap::new();
    let mut value = 0x2cab_8ce9u32;
    for i in 0..2048 {
        value = value.wrapping_mul(1664525).wrapping_add(1013904223);
        let key = match i % 17 {
            0 => 0,
            1 => usize::MAX,
            _ => ((value as usize) >> 26).rotate_right(3),
        };
        if (value >> 5) & 1 == 0 {
            let removed = expected.remove(&key);
            assert_eq!(legacy.remove(key), removed);
            assert_eq!(tree.remove(&mut columns, key), removed);
        } else {
            let actual = tree.insert(&mut columns, key);
            assert_eq!(actual, legacy.insert(key));
            if expected.len() == 32 || expected.contains_key(&key) {
                assert_eq!(actual, None);
            } else {
                let leaf = actual.expect("available");
                assert!(!expected.values().any(|&id| id == leaf));
                expected.insert(key, leaf);
            }
        }
        assert_eq!(expected.len(), tree.count());
        for (&k, &leaf) in &expected {
            let (result, steps) = tree.lookup(&columns, k);
            assert_eq!(legacy.lookup(k), (result, steps));
            assert_eq!(result, Some(leaf));
            assert!(steps <= usize::BITS);
        }
        let absent = 0x10ff;
        assert_eq!(tree.lookup(&columns, absent).0, None);
    }
    for (k, leaf) in expected {
        assert_eq!(tree.remove(&mut columns, k), Some(leaf));
    }
    assert_eq!(tree.count(), 0);
    assert_eq!(tree.lookup(&columns, 0), (None, 0));
}

#[test]
fn directory_requires_four_equal_column_lengths() {
    let mut columns = Columns {
        keys: &mut [0; 2],
        forks: &mut [Fork::default(); 2],
        leaves_free: &mut [0; 2],
        forks_free: &mut [0; 1],
    };
    assert!(Directory::initialize(&mut columns).is_none());
    let mut empty = Columns {
        keys: &mut [],
        forks: &mut [],
        leaves_free: &mut [],
        forks_free: &mut [],
    };
    let mut directory = Directory::initialize(&mut empty).expect("zero capacity");
    assert_eq!(directory.insert(&mut empty, 7), None);
    assert_eq!(directory.remove(&mut empty, 7), None);
}
