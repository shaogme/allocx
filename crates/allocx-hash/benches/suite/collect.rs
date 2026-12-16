//! Explicitly separate the panic-on-error adapter from fallible constructors.
use crate::{
    timing::{Cell, Clock},
    traces::{Build, Generator, Trace, XMap, XSet},
};
use std::{
    collections::{HashMap, HashSet},
    hint::black_box,
    time::Instant,
};

type Map = HashMap<u64, u64, Build>;
type Set = HashSet<u64, Build>;

pub(crate) struct Collect;

impl Collect {
    pub(crate) fn run(clock: &mut Clock, size: usize, seed: u64) {
        for (name, n) in [
            ("0", 0),
            ("1", 1),
            ("13", 13),
            ("14", 14),
            ("15", 15),
            ("123", 123),
            ("124", 124),
            ("256", 256),
            ("work", size),
        ] {
            let tr = Generator::make(n, seed);
            Self::cell(clock, &tr, name, "map");
            Self::cell(clock, &tr, name, "set");
        }
    }

    fn cell(clock: &mut Clock, tr: &Trace, name: &str, kind: &str) {
        let keys = || black_box(&tr.keys).iter().copied();
        let pairs = || keys().map(|k| (k, !k));
        let n = tr.keys.len();
        clock.run(
            Cell {
                id: format!("collect.{kind}.{name}"),
                n,
                units: 1,
                seed: tr.seed,
                signature: tr.signature,
            },
            || {
                if kind == "map" {
                    let s: Map = pairs().collect();
                    let x: XMap = pairs().collect();
                    assert_eq!((s.len(), x.len()), (n, n));
                    for k in keys() {
                        assert_eq!(s.get(&k), Some(&!k));
                        assert_eq!(x.get(&k), Some(&!k));
                    }
                } else {
                    let s: Set = keys().collect();
                    let x: XSet = keys().collect();
                    assert_eq!((s.len(), x.len()), (n, n));
                    assert!(keys().all(|k| s.contains(&k) && x.contains(&k)));
                }
                n as u64
            },
            |x, repeats| {
                let mut count = 0;
                let start = Instant::now();
                for _ in 0..repeats {
                    count = match (kind, x) {
                        ("map", true) => black_box(pairs().collect::<XMap>()).len(),
                        ("map", false) => black_box(pairs().collect::<Map>()).len(),
                        (_, true) => black_box(keys().collect::<XSet>()).len(),
                        (_, false) => black_box(keys().collect::<Set>()).len(),
                    };
                }
                (count as u64, start.elapsed())
            },
        );
    }
}
