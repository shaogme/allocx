//! Data generation happens before any timed operations.

use std::{
    cmp::Ordering,
    fmt::Debug,
    hint::black_box,
    io::{Error, Result},
    ops::RangeInclusive,
    time::{Duration, Instant},
};

use crate::Datum;

use super::{
    backend::Tree,
    cases::{Build, Case, Method, Op, Pattern},
};

/// Deterministic key or payload used to instantiate a tree-v1 family.
pub trait Word: Copy + Ord + Debug {
    /// Materialize a key or value from its logical identifier.
    fn word(id: u32) -> Self;

    /// Recover the logical identifier, or zero for a set payload.
    fn id(self) -> u32;
}

impl Word for u32 {
    fn word(id: u32) -> Self {
        id
    }

    fn id(self) -> u32 {
        self
    }
}

impl Word for () {
    fn word(_: u32) -> Self {}

    fn id(self) -> u32 {
        0
    }
}

pub(super) type Wide = [u32; 8];

impl Word for Wide {
    fn word(id: u32) -> Self {
        [id; 8]
    }

    fn id(self) -> u32 {
        self[0]
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) struct Costly(u32);

impl Ord for Costly {
    fn cmp(&self, other: &Self) -> Ordering {
        // Keep four-byte keys and the same total order. Make comparisons,
        // not key construction or memory footprint, the expensive part.
        let mut state = u64::from(self.0) << 32 | u64::from(other.0);
        for _ in 0..4 {
            black_box(splitmix(&mut state));
        }
        self.0.cmp(&other.0)
    }
}

impl PartialOrd for Costly {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Word for Costly {
    fn word(id: u32) -> Self {
        Self(id)
    }

    fn id(self) -> u32 {
        self.0
    }
}

fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut word = *state;
    word = (word ^ (word >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    word = (word ^ (word >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    word ^ (word >> 31)
}

fn shuffle<T>(slice: &mut [T], mut seed: u64) {
    for i in (1..slice.len()).rev() {
        let other = (splitmix(&mut seed) % (i + 1) as u64) as usize;
        slice.swap(i, other);
    }
}

fn fold(state: u64, word: u64) -> u64 {
    state
        .rotate_left(9)
        .wrapping_add(word)
        .wrapping_mul(0x9e37_79b9)
}

fn pair<K: Word, V: Word>((k, v): (K, V)) -> u64 {
    (u64::from(k.id()) << 32) | u64::from(v.id())
}

// Lookups sample the complete rank domain, not just its first 4,096
// elements. Use every rank (with repeats) for a smaller fixture. Miss
// ranks deliberately stop one short: 2*i+1 must lie between two live keys.
fn probes<K: Word>(pattern: Pattern, n: usize, mut state: u64) -> Vec<K> {
    let miss = matches!(pattern, Pattern::Miss | Pattern::RandomMiss);
    let extent = n as u64 - u64::from(miss);
    let hot = pattern == Pattern::Hot;
    let count = if hot { 410 } else { 4096 };
    let mut keys = Vec::with_capacity(4096);
    for i in 0..count {
        let left = i * extent / count;
        let right = (i + 1) * extent / count;
        let rank = left + splitmix(&mut state) % (right - left).max(1);
        keys.push(K::word(2 * rank as u32 + u32::from(miss)));
    }
    if hot {
        while keys.len() < 4096 {
            let rank = splitmix(&mut state) % (extent / 16);
            keys.push(K::word(2 * rank as u32));
        }
    }
    if !matches!(pattern, Pattern::Sequential | Pattern::Miss) {
        shuffle(&mut keys, state ^ 0x7368_7566);
    }
    keys
}

pub(super) struct Trace<K, V> {
    entries: Vec<(K, V)>,
    keys: Vec<K>,
    digest: u64,
    op: Op,
}

impl<K: Word, V: Word> Trace<K, V> {
    pub(super) fn new(case: &Case, n: usize, seed: u64) -> Self {
        let mut entries: Vec<_> = (0..n as u32)
            .map(|i| (K::word(2 * i), V::word(i + 1)))
            .collect();
        match case.order() {
            Build::Ascending => {}
            Build::Reverse => entries.reverse(),
            Build::Random => shuffle(&mut entries, seed ^ 0x726f_6f74),
        }
        let state = seed ^ 0x7072_6f62;
        let keys = match case.op() {
            Op::Lookup(pattern, _) => probes(pattern, n, state),
            Op::Remove(_) | Op::Update | Op::Mutate => {
                let mut keys: Vec<_> = (0..n as u32).map(|i| K::word(2 * i)).collect();
                if case.op() != Op::Remove(false) {
                    shuffle(&mut keys, state);
                }
                keys
            }
            _ => Vec::new(),
        };
        let digest = case
            .id()
            .bytes()
            .map(u64::from)
            .chain(entries.iter().copied().map(pair))
            .chain(keys.iter().map(|k| u64::from(k.id())))
            .fold(fold(seed, n as u64), fold);
        Self {
            entries,
            keys,
            digest,
            op: case.op(),
        }
    }

    pub(super) fn digest(&self) -> u64 {
        self.digest
    }

    pub(super) fn entries(&self) -> &[(K, V)] {
        &self.entries
    }

    fn bounds(&self) -> RangeInclusive<K> {
        let n = self.entries.len() as u32;
        if self.op == Op::RangeMiss {
            K::word(2 * n + 1)..=K::word(2 * n + 257)
        } else {
            K::word(2 * (n / 4))..=K::word(2 * (n * 3 / 4))
        }
    }

    fn sorted(&self) -> impl Iterator<Item = (K, V)> {
        let end = if self.op.empties() {
            0
        } else {
            self.entries.len() as u32
        };
        let increment = u32::from(matches!(self.op, Op::Update | Op::Mutate));
        (0..end).map(move |i| (K::word(2 * i), V::word(i + 1 + increment)))
    }
}

fn nth<K: Word, V: Word>(
    mut iter: impl DoubleEndedIterator<Item = (K, V)>,
    index: usize,
    back: bool,
) -> u64 {
    let value = if back {
        iter.nth_back(index)
    } else {
        iter.nth(index)
    };
    pair(value.expect("non-empty midpoint"))
}

fn alternate<K: Word, V: Word>(mut iter: impl DoubleEndedIterator<Item = (K, V)>) -> u64 {
    let mut digest = 0;
    while let Some(front) = iter.next() {
        digest = fold(digest, pair(front));
        if let Some(back) = iter.next_back() {
            digest = fold(digest, pair(back));
        }
    }
    digest
}

impl<K: Word, V: Word> Trace<K, V> {
    pub(super) fn fill<T: Tree<K, V>>(&self, tree: &mut T) -> u64 {
        let mut inserted = 0;
        for &(k, v) in &self.entries {
            let old = tree.insert_one(k, v).expect("insert failed");
            inserted += u64::from(old.is_none());
        }
        inserted
    }

    fn fixture<T: Tree<K, V>>(&self) -> T {
        let mut tree = T::empty();
        if self.op != Op::Insert {
            assert_eq!(self.fill(&mut tree), self.entries.len() as u64);
        }
        tree
    }

    fn lookup<T: Tree<K, V>>(&self, tree: &T, method: Method) -> u64 {
        match method {
            Method::Contains => self
                .keys
                .iter()
                .fold(0, |d, k| fold(d, u64::from(tree.contains(black_box(k))))),
            Method::Get => self.keys.iter().fold(0, |d, k| {
                fold(d, u64::from(black_box(tree.get(black_box(k))).is_some()))
            }),
            Method::Value => self.keys.iter().fold(0, |d, k| {
                let value = tree.get(black_box(k)).map_or(0, |v| v.id());
                fold(d, u64::from(value))
            }),
        }
    }

    fn update<T: Tree<K, V>>(&self, tree: &mut T) -> u64 {
        let mut digest = 0;
        for &k in &self.keys {
            let replacement = V::word(k.id() / 2 + 2);
            let previous = tree
                .insert_one(k, replacement)
                .expect("update failed")
                .expect("replacement key missing");
            digest = fold(digest, pair((k, previous)));
        }
        digest
    }

    fn apply<T: Tree<K, V>>(&self, tree: &mut T, copy: &mut Option<T>) -> u64 {
        let n = self.entries.len();
        match self.op {
            Op::Insert => self.fill(tree),
            Op::Lookup(_, method) => self.lookup(tree, method),
            Op::Update => self.update(tree),
            Op::Remove(_) => self.keys.iter().fold(0, |d, &k| {
                let v = tree.remove(&k).expect("remove hit");
                fold(d, pair((k, v)))
            }),
            Op::Mutate => self.keys.iter().fold(0, |d, &k| {
                let v = tree.mutate(&k).expect("get_mut hit");
                *v = V::word(v.id() + 1);
                fold(d, pair((k, *v)))
            }),
            Op::Clear => {
                tree.clear();
                tree.len() as u64
            }
            Op::Clone => {
                let duplicate = tree.duplicate();
                let size = duplicate.len() as u64;
                *copy = Some(duplicate);
                size
            }
            Op::Pop(last) => (0..n).fold(0, |d, _| fold(d, pair(tree.pop(last).expect("pop hit")))),
            Op::Iterate => tree.ordered().map(pair).fold(0, fold),
            Op::Interleaved => alternate(tree.ordered()),
            Op::Nth(back) => nth(tree.ordered(), n / 2, back),
            Op::Range => tree.between(self.bounds()).map(pair).fold(0, fold),
            Op::RangeMiss => tree.between(self.bounds()).count() as u64,
            Op::RangeNth(back) => {
                let midpoint = (3 * n / 4 - n / 4).div_ceil(2);
                nth(tree.between(self.bounds()), midpoint, back)
            }
        }
    }

    fn outcome<T: Tree<K, V>>(&self, tree: &T, digest: u64) -> Datum {
        Datum {
            units_per_iter: self.op.units(self.entries.len()).1,
            digest: fold(digest, tree.len() as u64),
        }
    }

    /// Check every key and value against an independent sorted oracle, including
    /// duplicate-set inserts, post-update payloads and the clone after copying.
    pub(super) fn check<T: Tree<K, V>>(&self) -> Result<Datum> {
        let mut tree = self.fixture::<T>();
        let mut copy = None;
        let result = self.apply(&mut tree, &mut copy);
        if !tree.ordered().eq(self.sorted())
            || copy.is_some_and(|map| !map.ordered().eq(self.sorted()))
            || tree.len() != self.sorted().count()
        {
            return Err(Error::other("tree contents or cardinality mismatch"));
        }
        Ok(self.outcome(&tree, result))
    }

    pub(super) fn runner<'a, T: Tree<K, V> + 'a>(
        &'a self,
    ) -> impl FnMut(usize) -> Result<(Datum, Duration)> + 'a {
        let mut shared = (!self.op.changes()).then(|| self.fixture::<T>());
        move |rounds| {
            // One clock interval per immutable batch, not per short query.
            // For clones the new tree must be dropped outside the interval.
            if let Some(tree) = &mut shared
                && self.op != Op::Clone
                && rounds != 0
            {
                let mut digest = 0;
                let start = Instant::now();
                for _ in 0..rounds {
                    digest = black_box(self.apply(black_box(tree), &mut None));
                }
                let elapsed = start.elapsed();
                return Ok((self.outcome(tree, digest), elapsed));
            }
            let mut total = Duration::ZERO;
            let mut previous = None;
            for _ in 0..rounds {
                let mut fresh;
                let tree = match &mut shared {
                    Some(existing) => existing,
                    None => {
                        fresh = self.fixture::<T>();
                        &mut fresh
                    }
                };
                let mut copy = None;
                let start = Instant::now();
                let digest = self.apply(black_box(tree), &mut copy);
                black_box((&tree, &copy));
                black_box(digest);
                total += start.elapsed();
                let result = self.outcome(tree, digest);
                if previous
                    .replace(result)
                    .is_some_and(|d| d.digest != result.digest)
                {
                    return Err(Error::other("inconsistent repeated trajectory"));
                }
            }
            Ok((
                previous.ok_or_else(|| Error::other("zero repetitions"))?,
                total,
            ))
        }
    }
}
