use core::{
    array,
    cell::Cell,
    hash::{BuildHasherDefault, Hash, Hasher},
};
use std::{
    hash::DefaultHasher,
    panic::{AssertUnwindSafe, catch_unwind},
};

use allocx_bench::HostSystem;
use allocx_hash::{HashMap, HashSet};

type Builder = BuildHasherDefault<DefaultHasher>;

#[derive(Debug, Eq, PartialEq)]
struct Collision(usize);

impl Hash for Collision {
    fn hash<H: Hasher>(&self, state: &mut H) {
        0_u8.hash(state);
    }
}

#[derive(Debug)]
struct Counted<'a> {
    drops: &'a Cell<u32>,
    fail: &'a Cell<bool>,
    visits: u32,
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
        assert!(!self.fail.replace(false), "drop");
    }
}

#[test]
fn swiss_retain_commits_only_visited_slots_on_unwind() {
    const N: usize = 38;
    for panic_in_drop in [false, true] {
        let drops: [_; N] = array::from_fn(|_| Cell::new(0));
        let fail = Cell::new(false);
        let mut map = HashMap::<Collision, _, _, _>::with_hasher_in(Builder::default(), HostSystem);
        for (i, slot) in drops.iter().enumerate() {
            map.try_insert(
                Collision(i),
                Counted {
                    drops: slot,
                    fail: &fail,
                    visits: 0,
                },
            )
            .expect("test storage");
        }
        // Force a mixture of tombstones, occupied controls and empty controls.
        for key in [0, 9, 20] {
            drop(map.remove(&Collision(key)).expect("seeded key"));
        }
        let mut calls = 0;
        let mut removed = [false; N];
        let mut seen = [false; N];
        let stopped = catch_unwind(AssertUnwindSafe(|| {
            map.retain(|key, value| {
                assert!(!seen[key.0]);
                seen[key.0] = true;
                value.visits += 1;
                calls += 1;
                if calls == 19 {
                    if panic_in_drop {
                        fail.set(true);
                        removed[key.0] = true;
                        return false;
                    }
                    panic!("callback");
                }
                removed[key.0] = key.0 % 3 == 0;
                !removed[key.0]
            });
        }));
        assert!(stopped.is_err());
        assert_eq!(calls, 19);
        let mut live = 0;
        for i in 0..N {
            let gone = [0, 9, 20].contains(&i) || removed[i];
            let value = map.get(&Collision(i));
            assert_eq!(value.is_none(), gone);
            assert_eq!(drops[i].get(), u32::from(gone));
            if let Some(value) = value {
                assert_eq!(value.visits, u32::from(seen[i]));
                live += 1;
            }
        }
        assert_eq!(map.len(), live);
        for (i, counter) in drops.iter().enumerate() {
            if !map.contains_key(&Collision(i)) {
                map.try_insert(
                    Collision(i),
                    Counted {
                        drops: counter,
                        fail: &fail,
                        visits: 0,
                    },
                )
                .expect("test storage");
            }
        }
        assert_eq!(map.len(), N);
        // Reinserted keys are reachable through the same colliding probe chain.
        assert!((0..N).all(|i| map.contains_key(&Collision(i))));
        drop(map);
        for i in 0..N {
            let replaced = [0, 9, 20].contains(&i) || removed[i];
            assert_eq!(drops[i].get(), 1 + u32::from(replaced));
        }
    }
}

#[test]
fn swiss_retain_handles_empty_sparse_and_full_groups() {
    let mut set = HashSet::<Collision, _, _>::with_hasher_in(Builder::default(), HostSystem);
    set.retain(|_| panic!("empty"));
    set.try_reserve(240).expect("test storage");
    for i in 0..47 {
        set.try_insert(Collision(i)).expect("test storage");
    }
    let mut seen = [false; 47];
    set.retain(|k| {
        assert!(!seen[k.0]);
        seen[k.0] = true;
        k.0 % 4 == 0
    });
    assert!(seen.into_iter().all(|v| v));
    assert_eq!(set.len(), 12);
    for i in 0..47 {
        assert_eq!(set.contains(&Collision(i)), i % 4 == 0);
    }
    set.retain(|_| false);
    assert!(set.is_empty());
    set.retain(|_| panic!("reserved empty"));
}

#[cfg(feature = "diagnostics")]
#[test]
fn swiss_retain_and_individual_erases_publish_identical_debris() {
    for keep_modulus in [1, 2, 5, 47] {
        let build = || {
            let mut map =
                HashMap::<Collision, usize, _, _>::with_hasher_in(Builder::default(), HostSystem);
            map.try_reserve(70).expect("test storage");
            for i in 0..68 {
                map.try_insert(Collision(i), i).expect("test storage");
            }
            // Seed real tombstones in a full group's probe chain.
            for i in [1, 7, 19, 26, 51] {
                assert_eq!(map.remove(&Collision(i)), Some(i));
            }
            map
        };
        let mut direct = build();
        let mut bulk = build();
        bulk.retain(|k, _| k.0.is_multiple_of(keep_modulus));
        for i in 0_usize..68 {
            if !i.is_multiple_of(keep_modulus) {
                direct.remove(&Collision(i));
            }
        }
        assert_eq!(direct.len(), bulk.len());
        assert_eq!(direct.diagnostics(), bulk.diagnostics());
        for i in 0..68 {
            assert_eq!(direct.get(&Collision(i)), bulk.get(&Collision(i)));
        }
    }
}
