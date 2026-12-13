use std::{
    collections::{BTreeMap as StdMap, BTreeSet as StdSet},
    fmt::Debug,
    hint::black_box,
    time::Instant,
};

use crate::{
    common::{Harness, SystemAllocator},
    statistics::Statistics,
    types::{CostlyKey, WideKey, WideValue},
};
#[cfg(feature = "benchmark-diagnostics")]
use allocx::btree::BTreeDiagnostics;
use allocx::btree::{BTreeMap, BTreeSet};

type Map = BTreeMap<u32, u32, SystemAllocator>;

// Include neither setup nor destruction in these intervals. Consume the
// result *before* reading the clock; never use Iterator::count for a scan.
fn elapsed<T>(f: impl FnOnce() -> T) -> u128 {
    let start = Instant::now();
    let result = black_box(f());
    let nanos = start.elapsed().as_nanos();
    drop(result);
    nanos
}

fn std_map(keys: &[u32]) -> StdMap<u32, u32> {
    let mut map = StdMap::new();
    for &k in keys {
        map.insert(k, k);
    }
    map
}

fn tree(keys: &[u32]) -> Map {
    let mut map = Map::new_in(SystemAllocator::new());
    for &k in keys {
        map.try_insert(k, k).expect("insert");
    }
    map
}

fn alternating<'a>(mut it: impl DoubleEndedIterator<Item = &'a u32>) -> u64 {
    let mut sum = 0_u64;
    while let Some(&k) = it.next() {
        sum += u64::from(k);
        if let Some(&k) = it.next_back() {
            sum += u64::from(k);
        }
    }
    sum
}

fn ranges(h: &Harness, history: &str, std: &StdMap<u32, u32>, map: &Map) {
    let n = map.len() as u32;
    assert!(std.iter().eq(map.iter()));
    // Even keys give genuine interior misses and hits, not just misses
    // above the maximum. Verify every hit bit and payload before timing.
    for i in 0..2 * n {
        assert_eq!(std.get(&i), map.get(&i));
    }
    let lo = n / 2;
    let hi = lo + n;
    macro_rules! pair {
        ($name:expr, $std:expr, $map:expr) => {
            h.run_pair(
                &format!("probe/{history}/{}", $name),
                || elapsed(|| $std),
                || elapsed(|| $map),
            );
        };
    }
    pair!(
        "construct",
        {
            black_box(&std.range(black_box(lo..hi)));
        },
        {
            black_box(&map.try_range(black_box(lo..hi)).expect("bounds"));
        }
    );
    pair!(
        "first",
        std.range(black_box(lo..hi)).next(),
        map.try_range(black_box(lo..hi)).expect("bounds").next()
    );
    for (name, bounds) in [
        ("outside", 2 * n..2 * n + 1),
        ("gap", 1..2),
        ("equal", lo..lo),
        ("one", lo..lo + 2),
        ("eight", lo..lo + 16),
        ("32", lo..lo + 64),
        ("256", lo..lo + 512),
        ("half", lo..hi),
        ("full", 0..2 * n),
    ] {
        assert!(
            std.range(bounds.clone())
                .eq(map.try_range(bounds.clone()).expect("bounds"))
        );
        pair!(
            name,
            std.range(black_box(bounds.clone()))
                .map(|p| u64::from(*p.1))
                .sum::<u64>(),
            map.try_range(black_box(bounds.clone()))
                .expect("bounds")
                .map(|p| u64::from(*p.1))
                .sum::<u64>()
        );
    }
    let skip = n as usize / 4;
    pair!(
        "nth",
        std.range(black_box(lo..hi)).nth(skip),
        map.try_range(black_box(lo..hi)).expect("bounds").nth(skip)
    );
    pair!(
        "nth-back",
        std.range(black_box(lo..hi)).nth_back(skip),
        map.try_range(black_box(lo..hi))
            .expect("bounds")
            .nth_back(skip)
    );
    pair!(
        "iterate",
        black_box(std).values().copied().map(u64::from).sum::<u64>(),
        black_box(map).values().copied().map(u64::from).sum::<u64>()
    );
    assert_eq!(alternating(std.values()), alternating(map.values()));
    pair!(
        "interleaved",
        alternating(black_box(std).values()),
        alternating(black_box(map).values())
    );
}

fn changes(h: &Harness, history: &str, keys: &[u32]) {
    let name = |op: &str| format!("probe/{history}/{op}");
    h.run_pair(
        &name("insert"),
        || elapsed(|| std_map(keys)),
        || elapsed(|| tree(keys)),
    );
    let (mut std, _) = h.profile(&name("std"), || std_map(keys));
    #[cfg(feature = "benchmark-diagnostics")]
    BTreeDiagnostics::reset();
    let (mut map, _) = h.profile(&name("allocx"), || tree(keys));
    #[cfg(feature = "benchmark-diagnostics")]
    {
        let counts = BTreeDiagnostics::snapshot();
        println!(
            "shape,{history},splits={},{:?}",
            counts.splits,
            map.diagnostic_structure()
        );
    }
    ranges(h, history, &std, &map);
    if history == "ascending" {
        let (bulk, _) = h.profile("probe/collect/std", || {
            keys.iter().map(|&k| (k, k)).collect()
        });
        ranges(h, "collect", &bulk, &map);
    }
    // Restore the same length after every remove/insert pair.
    fn mixed_std(map: &mut StdMap<u32, u32>, keys: &[u32]) -> u64 {
        let mut sum = 0;
        for &k in keys {
            let v = map.remove(&k).expect("removed");
            sum += u64::from(v);
            map.insert(k, v);
        }
        sum
    }
    fn mixed_tree(map: &mut Map, keys: &[u32]) -> u64 {
        let mut sum = 0;
        for &k in keys {
            let v = map.remove(&k).expect("removed");
            sum += u64::from(v);
            map.try_insert(k, v).expect("reinsert");
        }
        sum
    }
    {
        let mut reference = std_map(keys);
        let mut trial = tree(keys);
        assert_eq!(
            mixed_std(&mut reference, keys),
            mixed_tree(&mut trial, keys)
        );
        assert!(reference.iter().eq(trial.iter()));
    }
    h.run_pair(
        &name("mixed"),
        || {
            let mut m = std_map(keys);
            elapsed(|| mixed_std(&mut m, keys))
        },
        || {
            let mut m = tree(keys);
            elapsed(|| mixed_tree(&mut m, keys))
        },
    );
    h.run_pair(
        &name("replace"),
        || {
            elapsed(|| {
                for &k in keys {
                    black_box(std.insert(k, k));
                }
            })
        },
        || {
            elapsed(|| {
                for &k in keys {
                    black_box(map.try_insert(k, k).expect("replace"));
                }
            })
        },
    );
    h.run_pair(
        &name("remove"),
        || {
            let mut m = std_map(keys);
            elapsed(|| {
                for k in keys {
                    black_box(m.remove(k));
                }
            })
        },
        || {
            let mut m = tree(keys);
            elapsed(|| {
                for k in keys {
                    black_box(m.remove(k));
                }
            })
        },
    );
    h.run_pair(
        &name("clear"),
        || {
            let mut m = std_map(keys);
            elapsed(|| m.clear())
        },
        || {
            let mut m = tree(keys);
            elapsed(|| m.clear())
        },
    );
    #[cfg(feature = "benchmark-diagnostics")]
    {
        BTreeDiagnostics::reset();
        for key in keys {
            assert_eq!(map.remove(key), std.remove(key));
        }
        let counts = BTreeDiagnostics::snapshot();
        println!(
            "repair,{history},borrows={},merges={}",
            counts.borrows, counts.merges
        );
    }
}

fn wide<K: Ord + Copy + Debug>(h: &Harness, name: &str, keys: &[u32], convert: fn(u32) -> K) {
    let input = keys
        .iter()
        .map(|&k| (convert(k), WideValue::from_index(k)))
        .collect::<Vec<_>>();
    let standard = || {
        let mut m = StdMap::new();
        for &(k, v) in &input {
            m.insert(k, v);
        }
        m
    };
    let allocx = || {
        let mut m = BTreeMap::new_in(SystemAllocator::new());
        for &(k, v) in &input {
            m.try_insert(k, v).expect("wide");
        }
        m
    };
    let (std, _) = h.profile(&format!("probe/{name}/std"), standard);
    let (map, _) = h.profile(&format!("probe/{name}/allocx"), allocx);
    assert!(std.iter().eq(map.iter()));
    h.run_pair(
        &format!("probe/{name}/insert"),
        || elapsed(standard),
        || elapsed(allocx),
    );
    h.run_pair(
        &format!("probe/{name}/remove"),
        || {
            let mut m = standard();
            elapsed(|| {
                for (k, _) in &input {
                    black_box(m.remove(k));
                }
            })
        },
        || {
            let mut m = allocx();
            elapsed(|| {
                for (k, _) in &input {
                    black_box(m.remove(k));
                }
            })
        },
    );
}

pub(super) fn run(h: &Harness, n: u32) {
    println!(
        "sizes,iter={},range={}",
        size_of::<allocx::btree::Iter<'_, u32, u32>>(),
        size_of::<allocx::btree::Range<'_, u32, u32>>()
    );
    let mut keys: Vec<_> = (0..n).map(|k| k * 2).collect();
    changes(h, "ascending", &keys);
    let mut std = StdSet::new();
    let mut set = BTreeSet::new_in(SystemAllocator::new());
    for &k in &keys {
        std.insert(k);
        set.try_insert(k).expect("set");
    }
    assert!(std.iter().eq(set.iter()));
    h.run_pair(
        "probe/set/iterate",
        || elapsed(|| black_box(&std).iter().copied().map(u64::from).sum::<u64>()),
        || elapsed(|| black_box(&set).iter().copied().map(u64::from).sum::<u64>()),
    );
    h.run_pair(
        "probe/set/interleaved",
        || elapsed(|| alternating(black_box(&std).iter())),
        || elapsed(|| alternating(black_box(&set).iter())),
    );
    keys.reverse();
    changes(h, "reverse", &keys);
    let mut seed = h.seed();
    for i in (1..keys.len()).rev() {
        let j = Statistics::next_random(&mut seed) as usize % (i + 1);
        keys.swap(i, j);
    }
    changes(h, "random", &keys);
    wide(h, "costly", &keys, CostlyKey::from_index);
    wide(h, "wide", &keys, WideKey::from_index);
}
