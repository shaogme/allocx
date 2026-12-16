use crate::{
    timing::{Cell, Clock},
    traces::{Generator, Heap, Trace, XMap, XSet},
};
use allocx_hash::{Backend, InsertOutcome, SetInsertOutcome};
use std::{
    collections::{HashMap, HashSet},
    hash::{BuildHasher, Hash, Hasher, RandomState},
    hint::black_box,
    time::Instant,
};

#[cfg(feature = "tpht-chained")]
use allocx_hash::TphtChained as Selected;

#[cfg(not(feature = "tpht-chained"))]
use allocx_hash::Swiss as Selected;

#[derive(Clone, Copy, Eq, PartialEq)]
#[repr(align(128))]
struct Aligned(u64);

// Fixed cost to hash (one word), long common prefix for equality.
#[cfg(not(feature = "tpht-chained"))]
#[derive(Clone, Copy, Eq, PartialEq)]
struct LongPrefix([u64; 32]);

#[cfg(not(feature = "tpht-chained"))]
impl Hash for LongPrefix {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0[31].hash(state);
    }
}

#[derive(Clone, Copy)]
enum Mixing {
    Costly,
    Biased,
    Fingerprint,
    Constant,
}

#[derive(Clone, Copy)]
struct Builder(Mixing, u64);

struct State(Mixing, u64);

pub(crate) struct LayoutMatrix;

impl BuildHasher for Builder {
    type Hasher = State;

    fn build_hasher(&self) -> State {
        State(self.0, self.1)
    }
}

impl Hasher for State {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }

    fn write_u64(&mut self, v: u64) {
        self.1 = Generator::mix(v ^ self.1);
    }

    fn finish(&self) -> u64 {
        match self.0 {
            Mixing::Costly => (0..23).fold(self.1, |x, _| Generator::mix(x)),
            Mixing::Biased => self.1 & !255,
            Mixing::Fingerprint => self.1 & ((1_u64 << 57) - 1),
            Mixing::Constant => 0,
        }
    }
}

impl LayoutMatrix {
    pub(crate) fn run(clock: &mut Clock, tr: &Trace) {
        let short: Vec<u32> = (0..tr.keys.len() as u32)
            .map(|i| (i ^ (tr.seed as u32)).wrapping_mul(0x9e3779b9))
            .collect();
        Self::values(clock, tr, "u32", &short);
        Self::values(clock, tr, "u64", &tr.keys);
        Self::lookup(clock, tr, "u64.align128", &tr.keys, |i| Aligned(i as u64));
        #[cfg(not(feature = "tpht-chained"))]
        {
            let wide: Vec<_> = tr.keys.iter().map(|&k| [k; 4]).collect();
            Self::lookup(clock, tr, "k32.v8", &wide, |i| i as u64);
            let prefixes: Vec<_> = tr
                .keys
                .iter()
                .map(|&k| {
                    let mut words = [0; 32];
                    words[31] = k;
                    LongPrefix(words)
                })
                .collect();
            Self::lookup(clock, tr, "expensive-eq", &prefixes, |i| i as u64);
            Self::borrowed(clock, tr);
        }
        for (name, mode) in [
            ("mix24", Mixing::Costly),
            ("low8", Mixing::Biased),
            ("tag", Mixing::Fingerprint),
            ("constant", Mixing::Constant),
        ] {
            let n = if matches!(mode, Mixing::Constant) {
                128
            } else {
                tr.keys.len()
            };
            Self::builder(clock, tr, name, Builder(mode, Generator::mix(tr.seed)), n);
        }
        // One secret per process, shared by clone. Do not compare seeds across processes.
        Self::builder(clock, tr, "random", RandomState::new(), tr.keys.len());
        Self::patterns(clock, tr);
    }

    fn values<K: Hash + Eq + Copy>(clock: &mut Clock, tr: &Trace, key: &str, keys: &[K])
    where
        Selected: Backend<K>,
    {
        Self::lookup(clock, tr, &format!("{key}.v4"), keys, |i| i as u32);
        Self::lookup(clock, tr, &format!("{key}.v8"), keys, |i| i as u64);
        Self::lookup(clock, tr, &format!("{key}.v32"), keys, |i| [i as u64; 4]);
        Self::lookup(clock, tr, &format!("{key}.v256"), keys, |i| [i as u64; 32]);
        let mut s = HashSet::with_capacity_and_hasher(keys.len(), tr.builder);
        let mut x = XSet::<K>::with_hasher_in(tr.builder, Heap);
        x.try_reserve(keys.len()).expect("set");
        for &k in keys {
            assert!(s.insert(k));
            assert!(matches!(x.try_insert(k), Ok(SetInsertOutcome::Inserted)));
        }
        Self::read(
            clock,
            Self::cell(tr, &format!("set.{key}"), keys.len()),
            |local| {
                if local {
                    black_box(keys).iter().filter(|k| x.contains(*k)).count() as u64
                } else {
                    black_box(keys).iter().filter(|k| s.contains(*k)).count() as u64
                }
            },
            keys.len() as u64,
        );
    }

    fn lookup<K, V>(clock: &mut Clock, tr: &Trace, id: &str, keys: &[K], make: fn(usize) -> V)
    where
        K: Hash + Eq + Copy,
        V: Copy + Eq,
        Selected: Backend<K>,
    {
        let mut s = HashMap::with_capacity_and_hasher(keys.len(), tr.builder);
        let mut x = XMap::<K, V>::with_hasher_in(tr.builder, Heap);
        x.try_reserve(keys.len()).expect("map");
        for (i, &k) in keys.iter().enumerate() {
            let v = make(i);
            assert!(s.insert(k, v).is_none());
            assert!(matches!(x.try_insert(k, v), Ok(InsertOutcome::Inserted)));
        }
        for (i, k) in keys.iter().enumerate() {
            assert!(x.get(k) == Some(&make(i)) && s.get(k) == Some(&make(i)));
        }
        Self::read(
            clock,
            Self::cell(tr, &format!("map.{id}"), keys.len()),
            |local| {
                let keys = black_box(keys);
                if local {
                    keys.iter()
                        .filter(|k| black_box(x.get(*k)).is_some())
                        .count() as u64
                } else {
                    keys.iter()
                        .filter(|k| black_box(s.get(*k)).is_some())
                        .count() as u64
                }
            },
            keys.len() as u64,
        );
    }

    #[cfg(not(feature = "tpht-chained"))]
    fn borrowed(clock: &mut Clock, tr: &Trace) {
        let keys: Vec<_> = tr
            .keys
            .iter()
            .map(|k| format!("tenant/{k:064x}/object"))
            .collect();
        let mut s = HashMap::with_capacity_and_hasher(keys.len(), tr.builder);
        let mut x = XMap::<String>::with_hasher_in(tr.builder, Heap);
        x.try_reserve(keys.len()).expect("string map");
        for (i, k) in keys.iter().enumerate() {
            s.insert(k.clone(), i as u64);
            x.try_insert(k.clone(), i as u64).expect("owned");
        }
        let expected = (0..keys.len() as u64).sum();
        Self::read(
            clock,
            Self::cell(tr, "map.borrowed-str", keys.len()),
            |local| {
                let input = black_box(&keys);
                if local {
                    input
                        .iter()
                        .map(|k| x.get(k.as_str()).copied().unwrap_or(0))
                        .sum()
                } else {
                    input
                        .iter()
                        .map(|k| s.get(k.as_str()).copied().unwrap_or(0))
                        .sum()
                }
            },
            expected,
        );
    }

    fn builder<S: BuildHasher + Clone>(
        clock: &mut Clock,
        tr: &Trace,
        name: &str,
        builder: S,
        n: usize,
    ) {
        let mut s = HashMap::with_capacity_and_hasher(n, builder.clone());
        let mut x = XMap::<u64, u64, S>::with_hasher_in(builder, Heap);
        x.try_reserve(n).expect("builder test");
        for &k in &tr.keys[..n] {
            s.insert(k, !k);
            x.try_insert(k, !k).expect("builder test");
            assert_eq!(s.hasher().hash_one(k), x.hasher().hash_one(k));
        }
        Self::read(
            clock,
            Self::cell(tr, &format!("builder.{name}"), n),
            |local| {
                let input = black_box(&tr.miss[..n]);
                if local {
                    input.iter().filter(|k| x.contains_key(*k)).count() as u64
                } else {
                    input.iter().filter(|k| s.contains_key(*k)).count() as u64
                }
            },
            0,
        );
    }

    fn patterns(clock: &mut Clock, tr: &Trace) {
        let n = tr.keys.len();
        let mut s = HashMap::with_capacity_and_hasher(n, tr.builder);
        let mut x = XMap::with_hasher_in(tr.builder, Heap);
        x.try_reserve(n).expect("read patterns");
        for &k in &tr.keys {
            s.insert(k, !k);
            x.try_insert(k, !k).expect("read patterns");
        }
        let hot: Vec<_> = tr
            .keys
            .iter()
            .filter(|&k| tr.builder.hash_one(k) & 15 == 0)
            .copied()
            .collect();
        let hot = if hot.is_empty() { &tr.keys[..1] } else { &hot };
        for pattern in ["hot", "mixed", "hot-cold"] {
            let keys: Vec<_> = (0..n)
                .map(|i| match pattern {
                    "hot" => hot[i % hot.len()],
                    "mixed" if i % 2 == 0 => tr.miss[i],
                    "hot-cold" if i % 2 == 0 => hot[i % hot.len()],
                    _ => tr.hits[i],
                })
                .collect();
            let expected = if pattern == "mixed" { n / 2 } else { n };
            Self::read(
                clock,
                Self::cell(tr, &format!("pattern.{pattern}"), n),
                |local| {
                    let input = black_box(&keys);
                    if local {
                        input.iter().filter(|k| x.contains_key(*k)).count() as u64
                    } else {
                        input.iter().filter(|k| s.contains_key(*k)).count() as u64
                    }
                },
                expected as u64,
            );
        }
    }

    fn cell(tr: &Trace, name: &str, n: usize) -> Cell {
        Cell {
            id: format!("layout.{name}"),
            n,
            units: n,
            seed: tr.seed,
            signature: tr.signature,
        }
    }

    fn read(clock: &mut Clock, cell: Cell, f: impl Fn(bool) -> u64, expected: u64) {
        clock.run(
            cell,
            || {
                assert_eq!(f(false), expected);
                assert_eq!(f(true), expected);
                expected
            },
            |x, r| {
                let mut score = 0;
                let t = Instant::now();
                for _ in 0..r {
                    score = black_box(f(x));
                }
                (score, t.elapsed())
            },
        );
    }
}
