// Standalone lab executable, not a production feature. Profiling and timing
// have different builds: never put allocator or mutation counters in timings.
#[cfg(audit)]
mod audit;

use std::{env, fmt::Debug};

#[cfg(not(any(standard, audit)))]
use allocx_btree::BTreeMap;
#[cfg(not(any(standard, audit)))]
use allocx_core::{AllocError, AllocRequest, Allocate, Release};
#[cfg(not(any(standard, audit)))]
use std::{
    alloc::{GlobalAlloc, System},
    ptr::NonNull,
};

#[cfg(not(audit))]
use std::{hint::black_box, time::Instant};

#[cfg(standard)]
use std::collections::BTreeMap;

#[cfg(audit)]
use audit::Audit;

#[cfg(not(any(standard, audit)))]
struct Heap;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
#[repr(C, align(64))]
struct Key(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C, align(128))]
struct Value([u8; 64]);

struct Case {
    n: usize,
    seed: u64,
    history: String,
    batch: usize,
}

struct Data<K, V> {
    input: Vec<(K, V)>,
    queries: Vec<usize>,
    pairs: Vec<(K, V)>,
    gaps: Vec<K>,
}

// SAFETY: System handles every nonzero request with the supplied layout.
#[cfg(not(any(standard, audit)))]
unsafe impl Allocate for Heap {
    fn try_allocate(&self, r: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        // SAFETY: AllocRequest is valid and nonzero.
        NonNull::new(unsafe { System.alloc(*r.layout()) }).ok_or_else(AllocError::exhausted)
    }
}

// SAFETY: Heap is stateless and always uses System.
#[cfg(not(any(standard, audit)))]
unsafe impl Release for Heap {
    unsafe fn release(&self, p: NonNull<u8>, r: AllocRequest) {
        // SAFETY: The caller returns this live allocation with its original request.
        unsafe { System.dealloc(p.as_ptr(), *r.layout()) }
    }
}

fn permutation(n: usize, mut seed: u64) -> Vec<usize> {
    let mut order: Vec<_> = (0..n).collect();
    for i in (1..n).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        order.swap(i, (seed % (i as u64 + 1)) as usize);
    }
    order
}

impl<K: Copy, V: Copy> Data<K, V> {
    fn new(case: &Case, key: impl Fn(usize) -> K, value: impl Fn(usize) -> V) -> Self {
        let n = case.n;
        let pairs: Vec<_> = (0..n).map(|i| (key(2 * i), value(i))).collect();
        let queries = permutation(n, case.seed ^ 0xd08f_0023_6ced_3191);
        let order = match case.history.as_str() {
            "asc" => (0..n).collect(),
            "rev" => (0..n).rev().collect(),
            "random" => permutation(n, case.seed),
            _ => panic!("bad insertion history"),
        };
        Self {
            input: order.into_iter().map(|i| pairs[i]).collect(),
            gaps: queries.iter().map(|i| key(2 * (i % (n - 1)) + 1)).collect(),
            queries,
            pairs,
        }
    }
}

#[cfg(not(audit))]
fn timed(batch: usize, mut operation: impl FnMut() -> u64) -> u128 {
    let start = Instant::now();
    for _ in 0..batch {
        black_box(operation());
    }
    start.elapsed().as_nanos()
}

#[cfg(not(audit))]
fn measure<K: Ord + Copy + Debug, V: Copy + Eq + Debug>(
    case: &Case,
    d: &Data<K, V>,
    read: impl Fn(&V) -> u64,
) {
    let n = case.n;
    let batch = case.batch;
    let create = || {
        #[cfg(not(any(standard, audit)))]
        let mut m = BTreeMap::new_in(Heap);
        #[cfg(standard)]
        let mut m = BTreeMap::new();
        for &(k, v) in black_box(&d.input) {
            #[cfg(not(any(standard, audit)))]
            black_box(m.try_insert(k, v).unwrap());
            #[cfg(standard)]
            black_box(m.insert(k, v));
        }
        m
    };
    let mut m = create();
    let mut build = 0;
    for _ in 0..batch {
        drop(m);
        let start = Instant::now();
        m = create();
        build += start.elapsed().as_nanos();
    }
    assert_eq!(m.len(), n);
    assert!(m.iter().eq(d.pairs.iter().map(|(k, v)| (k, v))));
    let query = |rank: &dyn Fn(usize) -> usize| {
        d.queries
            .iter()
            .map(|&i| m.get(black_box(&d.pairs[rank(i)].0)).map_or(0, &read))
            .sum::<u64>()
    };
    let hits: Vec<_> = d.queries.iter().map(|&i| d.pairs[i].0).collect();
    let get = |keys: &[K]| {
        keys.iter()
            .map(|k| m.get(black_box(k)).map_or(0, &read))
            .sum::<u64>()
    };
    let expected = d.pairs.iter().map(|(_, v)| read(v)).sum::<u64>();
    assert_eq!(get(&hits), expected);
    assert_eq!(get(&d.gaps), 0);
    let hit = timed(batch, || get(&hits));
    let gap = timed(batch, || get(&d.gaps));
    print!("{build},{hit},{gap}");
    if env::var_os("LAB_GUARDS").is_some() {
        let width = n.min(64);
        let ranks: [&dyn Fn(usize) -> usize; 5] = [
            &|i| i % width,
            &|i| n / 2 - width / 2 + i % width,
            &|i| n - width + i % width,
            &|i| (i % width) * n / width,
            &|i| (i % width + i / 256 * width) % n,
        ];
        for rank in ranks {
            let cost = timed(batch, || query(rank));
            print!(",{cost}");
        }
        let contains = timed(batch, || {
            hits.iter()
                .filter(|k| m.contains_key(black_box(*k)))
                .count() as u64
        });
        print!(",{contains}");
        for len in [0, 1, 8] {
            let span = timed(batch, || {
                d.queries[..n / 4]
                    .iter()
                    .map(|&i| {
                        let left = i % (n - 8);
                        let range = black_box(d.pairs[left].0..d.pairs[left + len].0);
                        #[cfg(not(any(standard, audit)))]
                        let it = m.try_range(range).unwrap();
                        #[cfg(standard)]
                        let it = m.range(range);
                        it.map(|(_, v)| read(v)).sum::<u64>()
                    })
                    .sum()
            });
            print!(",{span}");
        }
        let ends = timed(8 * batch, || {
            let mut it = m.iter();
            let mut sum = 0;
            while let Some((_, v)) = it.next() {
                sum += read(v);
                if let Some((_, v)) = it.next_back() {
                    sum += read(v);
                }
            }
            sum
        });
        let nth = timed(8 * batch, || {
            let mut it = m.iter();
            let mut sum = 0;
            while let Some((_, v)) = it.nth(7) {
                sum += read(v);
            }
            sum
        });
        let replace = timed(batch, || {
            for &i in black_box(&d.queries) {
                let (k, v) = d.pairs[i];
                #[cfg(not(any(standard, audit)))]
                black_box(m.try_insert(k, v).unwrap());
                #[cfg(standard)]
                black_box(m.insert(k, v));
            }
            m.len() as u64
        });
        let mixed = timed(batch, || {
            for &i in &d.queries[..n / 4] {
                let (k, v) = d.pairs[i];
                black_box(m.remove(black_box(&k)).unwrap());
                #[cfg(not(any(standard, audit)))]
                black_box(m.try_insert(k, v).unwrap());
                #[cfg(standard)]
                black_box(m.insert(k, v));
            }
            m.len() as u64
        });
        assert!(m.iter().eq(d.pairs.iter().map(|(k, v)| (k, v))));
        print!(",{ends},{nth},{replace},{mixed}");
    }
    let mut delete = 0;
    for i in 0..batch {
        if i != 0 {
            m = create();
        }
        let start = Instant::now();
        let sum = hits
            .iter()
            .map(|k| read(&m.remove(black_box(k)).unwrap()))
            .sum::<u64>();
        delete += start.elapsed().as_nanos();
        assert_eq!(sum, expected);
        assert!(m.is_empty());
    }
    println!(",{delete}");
}

fn execute<K: Ord + Copy + Debug, V: Copy + Eq + Debug>(
    case: &Case,
    key: impl Fn(usize) -> K,
    value: impl Fn(usize) -> V,
    read: impl Fn(&V) -> u64,
) {
    let data = Data::new(case, key, value);
    #[cfg(audit)]
    Audit::profile(&data.input, &data.pairs, &data.gaps, &data.queries);
    #[cfg(audit)]
    let _ = (read, case.batch);
    #[cfg(not(audit))]
    measure(case, &data, read);
}

fn main() {
    let args: Vec<_> = env::args().collect();
    #[cfg(audit)]
    if args[1] == "verify" {
        Audit::check(env!("DEGREE").parse().unwrap());
        return;
    }
    let case = Case {
        n: args[2].parse().unwrap(),
        seed: args[3].parse().unwrap(),
        history: args[4].clone(),
        batch: args[5].parse().unwrap(),
    };
    assert!((9..=1_000_000).contains(&case.n) && case.batch > 0);
    match args[1].as_str() {
        "s" => execute(&case, |i| i as u32, |_| (), |_| 1),
        "m" => execute(&case, |i| i as u64, |i| i as u64 + 1, |v| *v),
        "b" => execute(&case, |i| i as u64, |i| [i as u8; 256], |v| v[0] as u64 + 1),
        "a" => execute(
            &case,
            |i| Key(i as u64),
            |i| Value([i as u8; 64]),
            |v| v.0[0] as u64 + 1,
        ),
        _ => panic!("bad family"),
    }
}
