//! Counterfactual controls on unmodified production code. Not a merge gate.
mod input;

use std::{
    collections::{BTreeMap as Reference, BTreeSet as RefSet, btree_map::Entry as RefEntry},
    env::args,
    hint::black_box,
    mem::replace,
    time::Instant,
};

use allocx_btree::{BTreeSet, Entry, InsertOutcome};
use input::{Heap, Map, Rng};

type StdMap = Reference<u32, u32>;

fn timed(f: impl FnOnce()) -> u128 {
    let start = Instant::now();
    f();
    start.elapsed().as_nanos()
}

fn pair(name: &str, mut reference: impl FnMut() -> u128, mut tree: impl FnMut() -> u128) {
    reference();
    tree();
    for i in 0..10 {
        let (s, a) = if i % 2 == 0 {
            (reference(), tree())
        } else {
            let a = tree();
            (reference(), a)
        };
        println!("sample,{name},{i},{s},{a}");
    }
}

fn maps(keys: &[u32]) -> (StdMap, Map) {
    let mut s = StdMap::new();
    let mut a = Map::new_in(Heap::default());
    for &k in keys {
        s.insert(k, k);
        a.try_insert(k, k).unwrap();
    }
    assert!(s.iter().eq(a.iter()));
    (s, a)
}

fn edit(history: &str, keys: &[u32], order: &[u32]) {
    let (s, a) = maps(keys);
    for pct in [100, 90, 50, 0] {
        let batch: Vec<_> = order
            .iter()
            .enumerate()
            .map(|(i, k)| {
                let q = k + u32::from(i >= order.len() * pct / 100);
                (q, !q)
            })
            .collect();
        for raw in [true, false] {
            let label = if raw { "raw" } else { "old" };
            macro_rules! measure {
                ($op:literal, $sm:ident, $am:ident, $k:ident, $v:ident, $first:expr, $second:expr) => {
                    pair(
                        &format!("edit/{history}/{pct}/{label}/{}", $op),
                        || {
                            let mut $sm = s.clone();
                            timed(|| {
                                for &($k, $v) in &batch {
                                    black_box($first);
                                }
                            })
                        },
                        || {
                            let mut $am = a.try_clone_in(Heap::default()).unwrap();
                            timed(|| {
                                for &($k, $v) in &batch {
                                    black_box($second);
                                }
                            })
                        },
                    );
                };
            }
            measure!(
                "get",
                sm,
                am,
                k,
                v,
                sm.get_mut(&k).map(|slot| replace(slot, v)),
                am.get_mut(&k).map(|slot| replace(slot, v))
            );
            measure!(
                "entry",
                sm,
                am,
                k,
                v,
                match sm.entry(k) {
                    RefEntry::Occupied(mut o) => Some(o.insert(v)),
                    RefEntry::Vacant(e) => {
                        e.insert(v);
                        None
                    }
                },
                match am.try_entry(k).unwrap() {
                    Entry::Occupied(mut o) => Some(o.insert(v)),
                    Entry::Vacant(e) => {
                        e.try_insert(v).unwrap();
                        None
                    }
                }
            );
            if raw {
                measure!(
                    "insert",
                    sm,
                    am,
                    k,
                    v,
                    sm.insert(k, v),
                    am.try_insert(k, v).unwrap()
                );
            } else {
                measure!(
                    "insert",
                    sm,
                    am,
                    k,
                    v,
                    sm.insert(k, v),
                    match am.try_insert(k, v).unwrap() {
                        InsertOutcome::Inserted => None,
                        InsertOutcome::Replaced { old_value, .. } => Some(old_value),
                    }
                );
            }
        }
    }
}

fn deletion(keys: &[u32], order: &[u32], name: &str) {
    let (s, a) = maps(keys);
    for (op, size) in [("remove", order.len()), ("mixed", 1), ("batch", 512)] {
        pair(
            &format!("delete/{name}/{op}"),
            || {
                let mut m = s.clone();
                timed(|| {
                    for chunk in order.chunks(size) {
                        for &k in chunk {
                            black_box(m.remove(&k).unwrap());
                        }
                        if op != "remove" {
                            for &k in chunk {
                                black_box(m.insert(k, k));
                            }
                        }
                    }
                })
            },
            || {
                let mut m = a.try_clone_in(Heap::default()).unwrap();
                timed(|| {
                    for chunk in order.chunks(size) {
                        for &k in chunk {
                            black_box(m.remove(&k).unwrap());
                        }
                        if op != "remove" {
                            for &k in chunk {
                                black_box(m.try_insert(k, k).unwrap());
                            }
                        }
                    }
                })
            },
        );
    }
}

fn scan<'a>(mut it: impl DoubleEndedIterator<Item = &'a u32>, mode: &str) -> u64 {
    let mut total = 0;
    match mode {
        "sum" => return it.copied().map(u64::from).sum(),
        "count" => {
            for x in it {
                black_box(x);
                total += 1;
            }
        }
        "alt" => {
            while let Some(k) = it.next() {
                total += u64::from(*k);
                if let Some(k) = it.next_back() {
                    total += u64::from(*k);
                }
            }
        }
        _ => {
            while let Some(k) = it.nth(15) {
                total += u64::from(*k);
            }
        }
    }
    total
}

fn iterators(history: &str, keys: &[u32]) {
    let (s, a) = maps(keys);
    let mut ss = RefSet::new();
    let mut aset = BTreeSet::new_in(Heap::default());
    for &k in keys {
        ss.insert(k);
        aset.try_insert(k).unwrap();
    }
    for mode in ["sum", "count", "alt", "nth"] {
        macro_rules! check {
            ($op:literal,$si:expr,$ai:expr) => {
                assert_eq!(scan($si, mode), scan($ai, mode));
                pair(
                    &format!("scan/{history}/{}/{mode}", $op),
                    || {
                        timed(|| {
                            black_box(scan($si, mode));
                        })
                    },
                    || {
                        timed(|| {
                            black_box(scan($ai, mode));
                        })
                    },
                );
            };
        }
        check!("iter", s.iter().map(|p| p.1), a.iter().map(|p| p.1));
        check!("values", s.values(), a.values());
        check!(
            "range",
            s.range(..).map(|p| p.1),
            a.try_range(..).unwrap().map(|p| p.1)
        );
        check!("set", ss.iter(), aset.iter());
    }
}

fn hits(history: &str, keys: &[u32], indices: &[u32], seed: u64) {
    let (mut s, mut a) = maps(keys);
    let n = keys.len() as u32;
    let query = Rng::queries(n as usize, seed);
    let hot = &query.iter().find(|p| p.0 == "hot").unwrap().1;
    for region in [
        "low", "middle", "high", "spread", "rotate", "1pct", "10pct", "all",
    ] {
        let q: Vec<_> = hot
            .iter()
            .zip(indices)
            .enumerate()
            .map(|(i, (&k, &mixed))| match region {
                "low" => k,
                "middle" => n - 64 + k,
                "high" => 2 * n - 128 + k,
                "spread" => 2 * ((k / 2) * n / 64),
                "rotate" => 2 * (((i / 128) as u32 * 479) % (n - 63)) + k,
                "1pct" => 2 * ((mixed / 2) % (n / 100)),
                "10pct" => 2 * ((mixed / 2) % (n / 10)),
                _ => mixed,
            })
            .map(|x| x & !1)
            .collect();
        for k in &q {
            assert_eq!(s.get(k), Some(k));
            assert_eq!(a.get(k), Some(k));
        }
        macro_rules! compare {
            ($name:literal,$sm:ident,$am:ident,$k:ident,$left:expr,$right:expr) => {{
                #[inline(never)]
                fn std_call($sm: &mut StdMap, $k: &u32) -> u32 {
                    $left
                }
                #[inline(never)]
                fn tree_call($am: &mut Map, $k: &u32) -> u32 {
                    $right
                }
                pair(
                    &format!("hot/{history}/{region}/{}/thin", $name),
                    || {
                        timed(|| {
                            for k in &q {
                                black_box(std_call(&mut s, k));
                            }
                        })
                    },
                    || {
                        timed(|| {
                            for k in &q {
                                black_box(tree_call(&mut a, k));
                            }
                        })
                    },
                );
                pair(
                    &format!("hot/{history}/{region}/{}/natural", $name),
                    || {
                        timed(|| {
                            let $sm = &mut s;
                            for $k in &q {
                                black_box($left);
                            }
                        })
                    },
                    || {
                        timed(|| {
                            let $am = &mut a;
                            for $k in &q {
                                black_box($right);
                            }
                        })
                    },
                );
            }};
        }
        compare!("value", sm, am, k, *sm.get(k).unwrap(), *am.get(k).unwrap());
        compare!(
            "get",
            sm,
            am,
            k,
            u32::from(black_box(sm.get(k)).is_some()),
            u32::from(black_box(am.get(k)).is_some())
        );
        compare!(
            "contains",
            sm,
            am,
            k,
            u32::from(sm.contains_key(k)),
            u32::from(am.contains_key(k))
        );
        compare!(
            "mut",
            sm,
            am,
            k,
            u32::from(black_box(sm.get_mut(k)).is_some()),
            u32::from(black_box(am.get_mut(k)).is_some())
        );
    }
}

fn main() {
    let n = args().nth(1).unwrap().parse::<u32>().unwrap();
    let seed = args().nth(2).unwrap().parse::<u64>().unwrap();
    let asc: Vec<_> = (0..2 * n).step_by(2).collect();
    let rev = asc.iter().rev().copied().collect::<Vec<_>>();
    let mut random = asc.clone();
    Rng::new(seed ^ 0x719d_41ae_b48f_900b).shuffle(&mut random);
    let mut order = asc.clone();
    Rng::new(seed ^ 0x26bd_3a65).shuffle(&mut order);
    for (history, keys) in [("ascending", &asc), ("random", &random), ("reverse", &rev)] {
        edit(history, keys, &order[..4096]);
        if history != "reverse" {
            hits(history, keys, &order[..4096], seed);
            iterators(history, keys);
        }
    }
    let edges: Vec<_> = (0..n as usize)
        .map(|i| if i % 2 == 0 { asc[i / 2] } else { rev[i / 2] })
        .collect();
    for (name, sort) in [
        ("ascending", &asc),
        ("reverse", &rev),
        ("random", &order),
        ("edges", &edges),
    ] {
        deletion(&random, sort, name);
    }
}
