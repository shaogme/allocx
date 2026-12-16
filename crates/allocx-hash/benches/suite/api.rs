use crate::{
    timing::{Cell, Clock},
    traces::{Build, Heap, Trace, XMap, XSet},
};
use allocx_hash::Entry;
use std::{
    array,
    collections::{HashMap, HashSet},
    hint::black_box,
    time::{Duration, Instant},
};

type Map = HashMap<u64, u64, Build>;
type Set = HashSet<u64, Build>;

pub(crate) struct Api;

struct Edit {
    elapsed: Duration,
    digest: u64,
}

impl Api {
    pub(crate) fn run(clock: &mut Clock, tr: &Trace) {
        let mut s = Map::with_hasher(tr.builder);
        let mut x = XMap::with_hasher_in(tr.builder, Heap);
        let mut a = Set::with_hasher(tr.builder);
        let mut b = XSet::with_hasher_in(tr.builder, Heap);
        let n = tr.keys.len();
        s.reserve(n);
        a.reserve(n);
        x.try_reserve(n).expect("preallocate");
        b.try_reserve(n).expect("preallocate");
        for &k in &tr.keys {
            s.insert(k, !k);
            x.try_insert(k, !k).expect("map");
            a.insert(k);
            b.try_insert(k).expect("set");
        }
        let probe = tr.hits[0];
        assert!(x.try_get_disjoint_mut([&probe, &probe]).is_err());
        assert_eq!(
            x.try_get_disjoint_mut([&tr.miss[0]; 2])
                .expect("duplicate miss"),
            [None, None]
        );
        let mut batches = |width| match width {
            0 => Self::batch::<0>(clock, tr, &mut s, &mut x),
            1 => Self::batch::<1>(clock, tr, &mut s, &mut x),
            4 => Self::batch::<4>(clock, tr, &mut s, &mut x),
            8 => Self::batch::<8>(clock, tr, &mut s, &mut x),
            16 => Self::batch::<16>(clock, tr, &mut s, &mut x),
            _ => Self::batch::<32>(clock, tr, &mut s, &mut x),
        };
        for width in [0, 1, 4, 8, 16, 32] {
            batches(width);
        }
        Self::algebra(clock, tr, &a, &b);
        Self::updates(clock, tr);
        Self::bulk(clock, tr);
    }

    fn cell(tr: &Trace, id: &str, units: usize) -> Cell {
        Cell {
            id: format!("api.{id}"),
            seed: tr.seed,
            n: tr.keys.len(),
            units,
            signature: tr.signature,
        }
    }

    fn batch<const N: usize>(clock: &mut Clock, tr: &Trace, s: &mut Map, x: &mut XMap) {
        for percent in [0, 50, 100] {
            if N == 0 && percent != 0 {
                continue;
            }
            let count = tr.keys.len() / N.max(1);
            let queries: Vec<[&u64; N]> = (0..count)
                .map(|batch| {
                    array::from_fn(|i| {
                        let j = batch * N + i;
                        if (j % 2) * 50 < percent {
                            &tr.hits[j]
                        } else {
                            &tr.miss[j]
                        }
                    })
                })
                .collect();
            for mutable in [false, true] {
                let op = if mutable { "disjoint" } else { "many" };
                let name = format!("map.{op}.{N}.{percent}");
                let mut read = |local: bool| {
                    let mut score = 0_u64;
                    for &keys in black_box(&queries) {
                        let result = match (local, mutable) {
                            (false, false) => keys.map(|k| s.get(k).copied()),
                            (true, false) => x.get_many(keys).map(|p| p.copied()),
                            (false, true) => s.get_disjoint_mut(keys).map(|p| p.map(|v| *v)),
                            (true, true) => x
                                .try_get_disjoint_mut(keys)
                                .expect("distinct hits")
                                .map(|p| p.map(|v| *v)),
                        };
                        for value in black_box(result) {
                            score = score.wrapping_add(value.unwrap_or(17));
                        }
                    }
                    score
                };
                let expected = {
                    let expected = queries
                        .iter()
                        .flatten()
                        .enumerate()
                        .fold(0_u64, |a, (i, k)| {
                            a.wrapping_add(if (i % 2) * 50 < percent { !**k } else { 17 })
                        });
                    assert_eq!(read(false), expected);
                    assert_eq!(read(true), expected);
                    expected
                };
                clock.run(
                    Self::cell(tr, &name, count),
                    || expected,
                    |local, r| {
                        let mut score = 0;
                        let start = Instant::now();
                        for _ in 0..r {
                            score = black_box(read(local));
                        }
                        (score, start.elapsed())
                    },
                );
            }
        }
    }

    fn algebra(clock: &mut Clock, tr: &Trace, a: &Set, b: &XSet) {
        let n = tr.keys.len();
        for factor in [1, 16] {
            for overlap in [0, 50, 100] {
                let mut rhs = Set::with_hasher(tr.builder);
                let mut other = XSet::with_hasher_in(tr.builder, Heap);
                let m = n * factor;
                rhs.reserve(m);
                other.try_reserve(m).expect("rhs reserve");
                let common = n * overlap / 100;
                // Start with a disjoint interval; extend with previously unused keys.
                for &k in tr.keys[..common].iter().chain(tr.fresh.iter()).take(m) {
                    rhs.insert(k);
                    other.try_insert(k).expect("rhs");
                }
                let mut k = 0_u64;
                while rhs.len() < m {
                    if !a.contains(&k) && rhs.insert(k) {
                        other.try_insert(k).expect("extra");
                    }
                    k += 1;
                }
                if clock.verifying() {
                    let ordered = |mut items: Vec<u64>| {
                        items.sort_unstable();
                        items
                    };
                    macro_rules! compare {
                        ($operation:ident) => {
                            assert_eq!(
                                ordered(a.$operation(&rhs).copied().collect()),
                                ordered(b.$operation(&other).copied().collect())
                            );
                        };
                    }
                    compare!(intersection);
                    compare!(union);
                    compare!(difference);
                    compare!(symmetric_difference);
                    let prefix = b.intersection(&other).take(8).copied().collect::<Vec<_>>();
                    assert!(prefix.iter().all(|k| a.contains(k) && rhs.contains(k)));
                    let mut seen = ordered(prefix);
                    seen.dedup();
                    assert_eq!(seen.len(), common.min(8));
                }
                for op in [
                    "intersect",
                    "union",
                    "diff",
                    "sym",
                    "subset",
                    "disjoint",
                    "prefix",
                ] {
                    let id = format!("set.{op}.{factor}.{overlap}");
                    let expected = match op {
                        "intersect" => common,
                        "union" => n + m - common,
                        "diff" => n - common,
                        "sym" => n + m - 2 * common,
                        "subset" => usize::from(common == n),
                        "disjoint" => usize::from(common == 0),
                        _ => common.min(8),
                    };
                    macro_rules! call {
                        ($a:expr,$b:expr) => {{
                            let left = black_box($a);
                            let right = black_box($b);
                            match op {
                                "intersect" => left.intersection(right).count(),
                                "union" => left.union(right).count(),
                                "diff" => left.difference(right).count(),
                                "sym" => left.symmetric_difference(right).count(),
                                "subset" => usize::from(left.is_subset(right)),
                                "disjoint" => usize::from(left.is_disjoint(right)),
                                _ => left.intersection(right).take(8).count(),
                            }
                        }};
                    }
                    let run = |local| {
                        if local {
                            call!(b, &other)
                        } else {
                            call!(a, &rhs)
                        }
                    };
                    clock.run(
                        Self::cell(tr, &id, 1),
                        || {
                            assert_eq!(run(false), expected);
                            assert_eq!(run(true), expected);
                            expected as u64
                        },
                        |local, r| {
                            let mut score = 0;
                            let start = Instant::now();
                            for _ in 0..r {
                                score = black_box(run(local)) as u64;
                            }
                            (score, start.elapsed())
                        },
                    );
                }
            }
        }
    }

    fn compare(clock: &mut Clock, cell: Cell, run: impl Fn(bool) -> Edit) {
        clock.run(
            cell,
            || {
                let expected = run(false).digest;
                assert_eq!(run(true).digest, expected);
                expected
            },
            |local, reps| {
                let mut elapsed = Duration::ZERO;
                let mut digest = 0;
                for _ in 0..reps {
                    let result = run(local);
                    elapsed += result.elapsed;
                    digest = result.digest;
                }
                (digest, elapsed)
            },
        );
    }

    fn updates(clock: &mut Clock, tr: &Trace) {
        let n = tr.keys.len();
        for op in [
            "get-mut",
            "remove-entry",
            "entry-hit",
            "entry-miss",
            "iter-mut",
            "retain-1",
            "retain-10",
            "retain-90",
            "clear-refill",
            "shrink",
        ] {
            let id = format!("map.{op}");
            Self::compare(clock, Self::cell(tr, &id, n), |local| {
                macro_rules! edit {
                    ($map:expr, $entry:expr, $insert:expr, $shrink:expr) => {{
                        let mut t = $map;
                        let insert = $insert;
                        for &k in &tr.keys {
                            insert(&mut t, k);
                        }
                        let mut score = 0_u64;
                        let start = Instant::now();
                        match op {
                            "get-mut" => {
                                for k in &tr.hits {
                                    *t.get_mut(k).expect("hit") ^= 1;
                                }
                            }
                            "remove-entry" => {
                                for k in &tr.hits {
                                    score = score.wrapping_add(t.remove_entry(k).expect("live").1);
                                }
                            }
                            "entry-hit" => {
                                for &k in &tr.hits {
                                    ($entry)(&mut t, k);
                                }
                            }
                            "entry-miss" => {
                                for &k in &tr.fresh {
                                    ($entry)(&mut t, k);
                                }
                            }
                            "iter-mut" => {
                                for (_, value) in t.iter_mut() {
                                    *value ^= 1;
                                }
                            }
                            "clear-refill" => {
                                t.clear();
                                for &k in &tr.fresh {
                                    insert(&mut t, k);
                                }
                            }
                            "shrink" => {
                                t.retain(|k, _| k % 100 < 10);
                                ($shrink)(&mut t);
                            }
                            _ => {
                                let pct = match op {
                                    "retain-1" => 1,
                                    "retain-10" => 10,
                                    _ => 90,
                                };
                                t.retain(|k, _| k % 100 < pct);
                            }
                        }
                        black_box((&t, score));
                        let elapsed = start.elapsed();
                        {
                            score ^= t.iter().fold(t.len() as u64, |sum, (k, v)| {
                                sum.wrapping_add(k.wrapping_add(v.rotate_left(3)))
                            });
                        }
                        Edit {
                            elapsed,
                            digest: score,
                        }
                    }};
                }
                if local {
                    edit!(
                        XMap::with_hasher_in(tr.builder, Heap),
                        |map: &mut XMap, k| match map.try_entry(k).expect("entry") {
                            Entry::Occupied(mut e) => {
                                *e.get_mut() ^= 1;
                            }
                            Entry::Vacant(e) => {
                                e.try_insert(!k).expect("vacant");
                            }
                        },
                        |m: &mut XMap, k: u64| {
                            m.try_insert(k, !k).expect("map");
                        },
                        |m: &mut XMap| m.try_shrink_to_fit().expect("shrink")
                    )
                } else {
                    edit!(
                        Map::with_hasher(tr.builder),
                        |map: &mut Map, k| {
                            map.entry(k).and_modify(|v| *v ^= 1).or_insert(!k);
                        },
                        |m: &mut Map, k: u64| {
                            m.insert(k, !k);
                        },
                        Map::shrink_to_fit
                    )
                }
            });
        }
    }

    fn bulk(clock: &mut Clock, tr: &Trace) {
        for op in [
            "take",
            "remove",
            "contains",
            "extract-first",
            "consume-first",
            "clone",
            "drop",
            "extend",
            "from-iter",
        ] {
            let id = format!("set.{op}");
            let units = if op.ends_with("first") {
                1
            } else {
                tr.keys.len()
            };
            Self::compare(clock, Self::cell(tr, &id, units), |local| {
                macro_rules! one {
                    ($new:expr,$clone:expr,$insert:expr,$extend:expr,$from:expr) => {{
                        // Early exit, consume and drop are end-to-end cells. Rebuilding
                        // outside a nanosecond-only timer would dominate the experiment.
                        let begin = Instant::now();
                        let mut t = $new;
                        if !matches!(op, "extend" | "from-iter") {
                            for &k in &tr.keys {
                                ($insert)(&mut t, k);
                            }
                        }
                        let mut result = 0_u64;
                        let start = if op.ends_with("first") || op == "drop" {
                            begin
                        } else {
                            Instant::now()
                        };
                        match op {
                            "take" => {
                                for k in &tr.hits {
                                    result = result.wrapping_add(t.take(k).expect("take"));
                                }
                            }
                            "remove" => {
                                for k in &tr.hits {
                                    result += u64::from(t.remove(k));
                                }
                            }
                            "contains" => {
                                for k in &tr.hits {
                                    result += u64::from(t.contains(k));
                                }
                            }
                            "extract-first" => {
                                result = u64::from(t.extract_if(|_| true).next().is_some());
                            }
                            "consume-first" => {
                                result = u64::from(black_box(t.into_iter().next()).is_some());
                                return Edit {
                                    elapsed: start.elapsed(),
                                    digest: result,
                                };
                            }
                            "clone" => drop(black_box(($clone)(&t))),
                            "drop" => {
                                drop(black_box(t));
                                return Edit {
                                    elapsed: start.elapsed(),
                                    digest: 0,
                                };
                            }
                            "extend" => ($extend)(&mut t),
                            _ => t = $from,
                        }
                        black_box((&t, result));
                        let elapsed = start.elapsed();
                        {
                            result ^= t.len() as u64;
                            if op != "extract-first" {
                                result ^= t.iter().copied().fold(0, u64::wrapping_add);
                            }
                        }
                        Edit {
                            elapsed,
                            digest: result,
                        }
                    }};
                }
                if local {
                    one!(
                        XSet::with_hasher_in(tr.builder, Heap),
                        |s: &XSet| s.try_clone().expect("clone"),
                        |s: &mut XSet, k| {
                            s.try_insert(k).expect("insert");
                        },
                        |s: &mut XSet| s.try_extend(&mut tr.keys.iter().copied()).expect("extend"),
                        XSet::try_from_iter_with_hasher_in(
                            tr.keys.iter().copied(),
                            tr.builder,
                            Heap
                        )
                        .ok()
                        .expect("from")
                    )
                } else {
                    one!(
                        Set::with_hasher(tr.builder),
                        Set::clone,
                        |s: &mut Set, k| {
                            s.insert(k);
                        },
                        |s: &mut Set| s.extend(tr.keys.iter().copied()),
                        {
                            let mut s = Set::with_hasher(tr.builder);
                            s.extend(tr.keys.iter().copied());
                            s
                        }
                    )
                }
            });
        }
    }
}
