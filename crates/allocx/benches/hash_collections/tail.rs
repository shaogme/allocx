use crate::{
    adapters::{LocalMap, LocalSet, StdMap, StdSet, Table},
    traces::{Generator, Trace},
};
use std::{fs, hint::black_box, time::Instant};

pub(crate) struct Tail {
    requests: String,
}

struct Distribution {
    values: Vec<u128>,
}

impl Distribution {
    fn new(n: usize) -> Self {
        Self {
            values: Vec::with_capacity(n),
        }
    }

    fn sample<T>(&mut self, f: impl FnOnce() -> T) {
        let start = Instant::now();
        black_box(f());
        self.values.push(start.elapsed().as_nanos());
    }

    fn emit(mut self, prefix: &str, name: &str, triggers: &str) {
        // The separate instrumented replay identified insertions that requested
        // a new allocation. Index this run *before* sorting its durations.
        let selected = triggers
            .split(':')
            .filter(|s| !s.is_empty())
            .map(|s| {
                let i: usize = s.parse().expect("insert index");
                format!("{i}={}", self.values[i])
            })
            .collect::<Vec<_>>()
            .join(":");
        self.values.sort_unstable();
        let n = self.values.len();
        let p = |q: usize| self.values[(q * n).div_ceil(1000) - 1];
        println!(
            "{prefix},{name},{n},{},{},{},{},{},{selected}",
            p(500),
            p(950),
            p(990),
            p(999),
            p(1000)
        );
    }
}

impl Tail {
    pub(crate) fn new(path: &str) -> Self {
        Self {
            requests: fs::read_to_string(path).expect("space replay"),
        }
    }

    pub(crate) fn header() {
        println!("side,kind,n,seed,signature,op,samples,p50,p95,p99,p999,max,allocation_ns");
    }

    pub(crate) fn run(&self, tr: &Trace, scale: usize) {
        self.one::<StdMap>(tr, scale, "std");
        self.one::<LocalMap>(tr, scale, "allocx");
        self.one::<StdSet>(tr, scale, "std");
        self.one::<LocalSet>(tr, scale, "allocx");
    }

    fn one<T: Table>(&self, tr: &Trace, scale: usize, side: &str) {
        let n = tr.keys.len();
        let prefix = format!("{side},{},{n},{},{:016x}", T::KIND, tr.seed, tr.signature);
        let events = |op| {
            let key = format!(
                "{side},core.{}.{op}.{scale},{n},{},{:016x},",
                T::KIND,
                tr.seed,
                tr.signature
            );
            self.requests
                .lines()
                .find(|s| s.starts_with(&key))
                .and_then(|s| s.rsplit(',').next())
                .expect("matching event set")
        };
        let dist = || Distribution::new(n);
        let mut clock = dist();
        let mut grow = dist();
        let mut delete = dist();
        let mut insert = dist();
        let mut hit = dist();
        let mut miss = dist();
        for &k in &tr.keys {
            clock.sample(|| black_box(k));
        }
        if scale == 875 {
            let mut table = T::empty(tr.builder);
            for &k in &tr.keys {
                grow.sample(|| table.put(k, Generator::value(k)));
            }
            assert_eq!(table.len(), n);
            grow.emit(&prefix, "grow", events("Grow"));
            drop(table);
            // Independent destructor-only slice. Never construct multiple full tables at once.
            let runs = (1_048_576 / n).clamp(4, 128);
            let mut destroy = Distribution::new(runs);
            for _ in 0..runs {
                let t = black_box(T::build(tr, true));
                destroy.sample(|| drop(t));
            }
            destroy.emit(&prefix, "drop", "");
        }
        let mut table = T::build(tr, true);
        for (i, &k) in tr.hits.iter().enumerate() {
            let f = tr.fresh[i];
            delete.sample(|| table.erase(k));
            insert.sample(|| table.put(f, Generator::value(f)));
            hit.sample(|| table.get(f));
            miss.sample(|| table.get(tr.miss[i]));
        }
        assert_eq!(table.len(), n);
        assert!(tr.fresh.iter().all(|k| table.get(*k).is_some()));
        clock.emit(&prefix, "clock", "");
        delete.emit(&prefix, "delete", "");
        insert.emit(&prefix, "insert", events("Churn"));
        hit.emit(&prefix, "hit", "");
        miss.emit(&prefix, "miss", "");
    }
}
