//! Scratch-only symmetric callers. Compile under both default and single CGU.
mod input;

use std::{
    collections::BTreeMap as StdMap,
    env::args,
    hint::black_box,
    ops::{
        Bound::{Excluded, Included},
        Range,
    },
    time::Instant,
};

use allocx_btree::BTreeMap;
use input::{Heap, Map, Rng};

type Reference = StdMap<u32, u32>;

fn timed(mut f: impl FnMut()) -> u128 {
    let now = Instant::now();
    for _ in 0..8 {
        f();
    }
    now.elapsed().as_nanos()
}

fn pair(name: &str, mut std: impl FnMut(), mut tree: impl FnMut()) {
    std();
    tree();
    for i in 0..10 {
        let (s, a) = if i % 2 == 0 {
            (timed(&mut std), timed(&mut tree))
        } else {
            let a = timed(&mut tree);
            (timed(&mut std), a)
        };
        println!("sample,{name},{i},{s},{a}");
    }
}

#[inline(never)]
fn std_sum(m: &Reference, r: Range<u32>) -> u64 {
    m.range(r).map(|(_, v)| u64::from(*v)).sum()
}

#[inline(never)]
fn tree_sum(m: &Map, r: Range<u32>) -> u64 {
    m.try_range(r).unwrap().map(|(_, v)| u64::from(*v)).sum()
}

fn guard(history: &str, keys: &[u32], batch: &[u32]) {
    let mut s = StdMap::new();
    let mut a = Map::new_in(Heap::default());
    for &k in keys {
        s.insert(k, k);
        a.try_insert(k, k).unwrap();
    }
    println!("profile,{history},{}", a.allocator().live_bytes());
    for (label, length) in [("one", 1), ("gap", 0), ("eight", 8), ("256", 256)] {
        let bounds: Vec<_> = batch
            .iter()
            .map(|&k| {
                if length == 0 {
                    (k + 1)..(k + 2)
                } else {
                    k..k + if length == 1 { 1 } else { 2 * length }
                }
            })
            .collect();
        for b in &bounds {
            assert_eq!(std_sum(&s, b.clone()), tree_sum(&a, b.clone()));
        }
        pair(
            &format!("{history}/{label}/thin"),
            || {
                for r in &bounds {
                    black_box(std_sum(&s, black_box(r.clone())));
                }
            },
            || {
                for r in &bounds {
                    black_box(tree_sum(&a, black_box(r.clone())));
                }
            },
        );
        pair(
            &format!("{history}/{label}/natural"),
            || {
                for r in &bounds {
                    black_box(
                        s.range(black_box(r.clone()))
                            .map(|(_, v)| u64::from(*v))
                            .sum::<u64>(),
                    );
                }
            },
            || {
                for r in &bounds {
                    black_box(
                        a.try_range(black_box(r.clone()))
                            .unwrap()
                            .map(|(_, v)| u64::from(*v))
                            .sum::<u64>(),
                    );
                }
            },
        );
    }
    // A common 96-byte prefix exercises Borrow<str> and long comparisons.
    let text = |i: u32| format!("{i:0106}");
    let mut xs = StdMap::new();
    let mut xa = BTreeMap::new_in(Heap::default());
    for &k in keys {
        xs.insert(text(k), [k; 8]);
        xa.try_insert(text(k), [k; 8]).unwrap();
    }
    for (name, delta) in [("small", 16), ("early", keys.len() as u32)] {
        let owned: Vec<_> = batch
            .iter()
            .map(|&k| {
                let lo = if name == "early" { k / 2 } else { k };
                (text(lo), text(lo + delta))
            })
            .collect();
        let bounds: Vec<_> = owned
            .iter()
            .map(|(l, r)| (Included(l.as_str()), Excluded(r.as_str())))
            .collect();
        for b in &bounds {
            assert_eq!(
                xs.range::<str, _>(*b).next(),
                xa.try_range::<str, _>(*b).unwrap().next()
            );
        }
        pair(
            &format!("{history}/string-{name}/first"),
            || {
                for b in &bounds {
                    black_box(xs.range::<str, _>(black_box(*b)).next());
                }
            },
            || {
                for b in &bounds {
                    black_box(xa.try_range::<str, _>(black_box(*b)).unwrap().next());
                }
            },
        );
    }
}

fn main() {
    let n = args().nth(1).unwrap().parse().unwrap();
    let seed = args().nth(2).unwrap().parse().unwrap();
    let mut keys: Vec<_> = (0..2 * n as u32).step_by(2).collect();
    let queries = Rng::queries(n, seed)
        .into_iter()
        .find(|p| p.0 == "shuffled")
        .unwrap()
        .1;
    for history in ["ascending", "random"] {
        if history == "random" {
            Rng::new(seed ^ 0x719d_41ae_b48f_900b).shuffle(&mut keys);
        }
        guard(history, &keys, &queries[..512]);
    }
}
