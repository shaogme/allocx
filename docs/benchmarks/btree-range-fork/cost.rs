//! Structural instrumentation for scratch copies only. Never linked to timers.
mod input;

use std::{
    cmp::Ordering,
    env::args,
    mem::size_of,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

use allocx_btree::{BTreeDiagnostics, BTreeMap, InsertOutcome, Iter, Range, take};
use input::{Heap, Rng};

type Map = BTreeMap<Key, u32, Heap>;
const MASK: u32 = (1 << 30) - 1;
const INPUT: u32 = 1 << 30;
const END: u32 = 1 << 31;
static COUNTS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

#[derive(Debug)]
#[repr(transparent)]
struct Key(u32);

impl PartialEq for Key {
    fn eq(&self, rhs: &Self) -> bool {
        self.0 & MASK == rhs.0 & MASK
    }
}

impl Eq for Key {}

impl PartialOrd for Key {
    fn partial_cmp(&self, rhs: &Self) -> Option<Ordering> {
        Some(self.cmp(rhs))
    }
}

impl Ord for Key {
    fn cmp(&self, rhs: &Self) -> Ordering {
        if self.0 <= MASK || rhs.0 & END == 0 {
            COUNTS[usize::from(rhs.0 & END != 0)].fetch_add(1, Relaxed);
        }
        (self.0 & MASK).cmp(&(rhs.0 & MASK))
    }
}

fn reset() {
    take();
    for c in &COUNTS {
        c.store(0, Relaxed);
    }
    BTreeDiagnostics::reset();
}

fn tree(keys: &[u32]) -> Map {
    let mut map = Map::new_in(Heap::default());
    for &k in keys {
        map.try_insert(Key(k), k).expect("build");
    }
    map
}

fn ranges(history: &str, map: &Map, stems: &[u32]) {
    let height = map.diagnostic_structure().height;
    assert_eq!(height, 4);
    let n = map.len();
    let mut depth = vec![height; n];
    let mut exemplars = [None; 5];
    for (i, d) in depth.iter_mut().enumerate() {
        map.diagnostic_search(&Key(2 * i as u32), |step| {
            if step.found {
                *d = step.depth;
                if i > 0
                    && i + 1 < n
                    && (!step.leaf || step.slot > 0 && step.slot + 1 < step.entries)
                {
                    exemplars[*d] = Some(2 * i as u32 - 2);
                }
            }
        });
    }
    for (name, width) in [("gap", 0), ("one", 1), ("eight", 8), ("three", 3)] {
        let mut stats = [[0_usize; 7]; 5];
        let examples = exemplars.map(Option::unwrap);
        let queries = if width == 3 { &examples } else { stems };
        for &k in queries {
            let lo = k + u32::from(width == 0);
            let hi = k + (2 * width).max(2) - u32::from(width == 1);
            let start = k as usize / 2;
            let stop = (start + width as usize).min(n);
            let d = depth[start..stop].iter().copied().min().unwrap_or(height);
            reset();
            let range = map
                .try_range(Key(lo | INPUT)..Key(hi | END))
                .expect("bounds");
            let [frames, children, ..] = take();
            let count = range.count();
            let crossed = take()[2];
            assert_eq!(count, stop - start);
            assert_eq!(
                crossed,
                depth[start..stop].iter().filter(|&&x| x < height).count()
            );
            let totals = &mut stats[d];
            let row = [
                1,
                COUNTS[0].load(Relaxed),
                COUNTS[1].load(Relaxed),
                frames,
                children,
                count,
                crossed,
            ];
            for (value, n) in totals.iter_mut().zip(row) {
                *value += n;
            }
        }
        for (d, row) in stats.iter().enumerate() {
            if row[0] > 0 {
                println!(
                    "range,{history},{name},{d},{},{},{},{},{},{},{}",
                    row[0], row[1], row[2], row[3], row[4], row[5], row[6]
                );
            }
        }
    }
}

fn report(history: &str, op: &str, count: usize) {
    let c = BTreeDiagnostics::snapshot();
    let [_, _, _, path, bytes, collapse, alloc, removed, replaced] = take();
    let cmp = COUNTS[0].load(Relaxed);
    println!(
        "edit,{history},{op},{count},{cmp},{path},{bytes},{alloc},{removed},{replaced},{},{},{},{collapse}",
        c.splits, c.borrows, c.merges
    );
}

fn changes(history: &str, keys: &[u32], order: &[u32]) {
    for pct in [100, 90, 50, 0] {
        let mut map = tree(keys);
        reset();
        for (i, &k) in order.iter().enumerate() {
            let miss = i >= order.len() * pct / 100;
            let q = (k + u32::from(miss)) | INPUT;
            match map.try_insert(Key(q), !k).expect("insert or replace") {
                InsertOutcome::Replaced {
                    old_value,
                    unused_key,
                } => {
                    assert!(!miss && old_value == k && unused_key.0 == q);
                }
                InsertOutcome::Inserted => assert!(miss),
            }
        }
        report(history, &format!("update-{pct}"), order.len());
        for (k, _) in &map {
            if k.0.is_multiple_of(2) {
                assert!(k.0 <= MASK);
            }
        }
    }
}

fn deletion(keys: &[u32], order: &[u32], name: &str) {
    for op in ["remove", "mixed", "batch"] {
        let mut map = tree(keys);
        reset();
        for chunk in order.chunks(if op == "mixed" { 1 } else { 512 }) {
            for &k in chunk {
                assert_eq!(map.remove(&Key(k)), Some(k));
            }
            if op != "remove" {
                for &k in chunk {
                    map.try_insert(Key(k), k).expect("restore");
                }
            }
        }
        report(name, op, order.len());
        assert_eq!(map.len(), if op == "remove" { 0 } else { keys.len() });
    }
}

fn main() {
    let n = args().nth(1).unwrap().parse::<usize>().unwrap();
    let seed = args().nth(2).unwrap().parse::<u64>().unwrap();
    let batch = Rng::queries(n, seed)
        .into_iter()
        .find(|p| p.0 == "shuffled")
        .unwrap()
        .1;
    let asc: Vec<u32> = (0..2 * n as u32).step_by(2).collect();
    let rev = asc.iter().rev().copied().collect::<Vec<_>>();
    let mut random = asc.clone();
    Rng::new(seed ^ 0x719d_41ae_b48f_900b).shuffle(&mut random);
    let mut order = asc.clone();
    Rng::new(seed ^ 0x26bd_3a65).shuffle(&mut order);
    println!(
        "bytes,range,{},iter,{}",
        size_of::<Range<u32, u32>>(),
        size_of::<Iter<u32, u32>>()
    );
    for (history, keys) in [("ascending", &asc), ("random", &random), ("reverse", &rev)] {
        let map = tree(keys);
        println!(
            "shape,{history},{},{:?}",
            map.allocator().live_bytes(),
            map.diagnostic_structure()
        );
        ranges(history, &map, &batch[..512]);
        changes(history, keys, &order);
    }
    let edges: Vec<_> = (0..n)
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
