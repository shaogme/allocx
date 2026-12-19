use allocx_bench::{BenchConfig, Comparison, Datum, HostSystem, Output, Stage, Workload};
use allocx_indextree::{Forest, Position};
use indextree::Arena;
use std::{
    hint::black_box,
    io::{Error, Result},
    iter::from_fn,
    time::{Duration, Instant},
};

use super::backend::Digest;

pub(super) struct Roots;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Dense,
    Holes,
    Children,
    Reordered,
    Reused,
    Small,
    Singleton,
    SixtyFour,
    Wide,
    Subrange,
    Shuffled,
    Density(usize, bool),
    Mixed(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    Old,
    New,
    Linked,
    Upstream,
    Ids,
    Next,
    Reverse,
}

#[derive(Clone, Copy)]
struct Case(&'static str, Shape, Reading, Reading);

const CASES: &[Case] = &[
    Case(
        "indextree.entries-vs-linked",
        Shape::Dense,
        Reading::Linked,
        Reading::New,
    ),
    Case(
        "indextree.entries-dense",
        Shape::Dense,
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.entries-upstream",
        Shape::Dense,
        Reading::Upstream,
        Reading::New,
    ),
    Case(
        "indextree.entries-sparse",
        Shape::Holes,
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.entries-children",
        Shape::Children,
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.entries-reordered",
        Shape::Reordered,
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.entries-reused",
        Shape::Reused,
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.entries-small",
        Shape::Small,
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.entries-next",
        Shape::Dense,
        Reading::Old,
        Reading::Next,
    ),
    Case(
        "indextree.entries-reverse",
        Shape::Dense,
        Reading::Old,
        Reading::Reverse,
    ),
    Case(
        "indextree.entries-keys",
        Shape::Dense,
        Reading::Ids,
        Reading::Ids,
    ),
];

const EXTRA: &[Case] = &[
    Case(
        "indextree.roots-one",
        Shape::Singleton,
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.roots-64",
        Shape::SixtyFour,
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.roots-wide",
        Shape::Wide,
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.roots-subrange",
        Shape::Subrange,
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.roots-shuffled",
        Shape::Shuffled,
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.roots-holes10",
        Shape::Density(10, false),
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.roots-holes50",
        Shape::Density(2, false),
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.roots-children10",
        Shape::Density(10, true),
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.roots-children50",
        Shape::Density(2, true),
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.roots-write-read1",
        Shape::Mixed(1),
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.roots-write-read8",
        Shape::Mixed(8),
        Reading::Old,
        Reading::New,
    ),
    Case(
        "indextree.roots-write-read64",
        Shape::Mixed(64),
        Reading::Old,
        Reading::New,
    ),
];

struct Fixture<const W: usize> {
    forest: Forest<[u64; W], HostSystem>,
    upstream: Arena<[u64; W]>,
    order: Vec<u64>,
}

impl<const W: usize> Fixture<W> {
    fn new(n: usize, seed: u64, shape: Shape) -> Self {
        let mut forest = Forest::try_with_capacity_in(n, HostSystem).expect("fixture memory");
        let mut upstream = Arena::with_capacity(n);
        let mut keys = Vec::with_capacity(n);
        let mut order = Vec::with_capacity(n);
        for i in 0..n {
            let v = (i as u64 ^ seed).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let root = match shape {
                Shape::Children => i % 100 == 0,
                Shape::Density(step, true) => i % step == 0,
                Shape::Subrange => i == 0 || (n / 4..3 * n / 4).contains(&i),
                _ => true,
            };
            let pos = if root {
                Position::LastRoot
            } else {
                Position::LastChild(keys[0])
            };
            keys.push(
                forest
                    .try_insert_at(pos, [v; W])
                    .expect("known fixture entry"),
            );
            if root {
                order.push(v);
            }
            if shape == Shape::Dense {
                upstream.new_node([v; W]);
            }
        }
        if shape == Shape::Subrange {
            forest
                .move_subtree(keys[0], Position::LastChild(keys[n / 4]))
                .expect("independent root");
            order.remove(0);
        }
        if shape == Shape::Shuffled {
            let mut indices: Vec<_> = (0..n).collect();
            let mut rng = seed;
            for end in (1..n).rev() {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                indices.swap(end, (rng >> 32) as usize % (end + 1));
            }
            for &index in &indices {
                forest.make_root_last(keys[index]).expect("known live root");
            }
            order = indices.iter().map(|&i| order[i]).collect();
        }
        if let Shape::Density(step, false) = shape {
            for (i, &id) in keys.iter().enumerate() {
                if i % step != 0 {
                    forest.erase_subtree(id).expect("known live root");
                }
            }
            order = order.into_iter().step_by(step).collect();
        }
        if matches!(shape, Shape::Holes | Shape::Reused) {
            for (i, &id) in keys.iter().enumerate() {
                if i % 100 != 0 {
                    forest.erase_subtree(id).expect("known fixture entry");
                }
            }
            order = order.into_iter().step_by(100).collect();
            if shape == Shape::Reused {
                for i in 0..n / 4 {
                    let v = !(seed.wrapping_add(i as u64));
                    forest
                        .try_insert_at(Position::LastRoot, [v; W])
                        .expect("known fixture entry");
                    order.push(v);
                }
            }
        }
        if shape == Shape::Reordered {
            // Keep the two physical endpoints unchanged while reversing every interior node.
            for &id in &keys[2..n - 1] {
                forest
                    .move_subtree(id, Position::After(keys[0]))
                    .expect("known fixture entry");
            }
            order[1..n - 1].reverse();
        }
        Self {
            forest,
            upstream,
            order,
        }
    }

    #[inline(never)]
    fn old(&self, rev: bool) -> Datum {
        let f = &self.forest;
        if rev {
            Digest::collect(
                f.roots()
                    .rev()
                    .map(|id| f.get(id).expect("known fixture entry")[0]),
            )
        } else {
            Digest::collect(
                f.roots()
                    .map(|id| f.get(id).expect("known fixture entry")[0]),
            )
        }
    }

    #[inline(never)]
    fn new_fold(&self) -> Datum {
        Digest::collect(self.forest.root_entries().map(|(_, v)| v[0]))
    }

    #[inline(never)]
    fn linked_fold(&self) -> Datum {
        let mut key = self.forest.roots().next();
        let mut data = Datum {
            units_per_iter: 0,
            digest: 0,
        };
        while let Some(id) = key {
            let node = self.forest.node(id).expect("known fixture entry");
            key = node.next_sibling();
            data.units_per_iter += 1;
            data.digest = Digest::add(data.digest, node.value()[0]);
        }
        data
    }

    #[inline(never)]
    fn id_check(&self) -> Datum {
        // Count by actually consuming each key, never Iterator::count on a size hint.
        Digest::collect(self.forest.roots().map(|id| {
            black_box(id);
            1
        }))
    }

    fn read(&self, how: Reading, reverse: bool) -> Datum {
        match how {
            Reading::Old => self.old(reverse),
            Reading::Linked => self.linked_fold(),
            Reading::New => self.new_fold(),
            Reading::Ids => self.id_check(),
            Reading::Next => {
                let mut it = self.forest.root_entries();
                Digest::collect(from_fn(|| it.next().map(|(_, v)| v[0])))
            }
            Reading::Reverse => {
                Digest::collect(self.forest.root_entries().rev().map(|(_, v)| v[0]))
            }
            Reading::Upstream => Digest::collect(
                self.upstream
                    .roots()
                    .map(|id| self.upstream.get_data(id).expect("known fixture entry")[0]),
            ),
        }
    }

    fn mixed_expected(&self, k: usize) -> Datum {
        let rotated = Digest::collect(
            self.order
                .iter()
                .cycle()
                .skip(1)
                .take(self.order.len())
                .copied(),
        );
        let plain = Digest::collect(self.order.iter().copied());
        let mut digest = 0;
        for step in 0..2 * k {
            digest = Digest::add(
                digest,
                if step < k {
                    rotated.digest
                } else {
                    plain.digest
                },
            );
        }
        Datum {
            digest,
            units_per_iter: 2 * k as u64 * plain.units_per_iter,
        }
    }

    fn measure_mixed(
        n: usize,
        count: usize,
        seed: u64,
        k: usize,
        how: Reading,
    ) -> Result<(Datum, Duration)> {
        let mut f = Self::new(count, seed, Shape::Dense);
        let first = f.forest.roots().next().expect("nonempty fixture");
        let mut data = Datum {
            digest: 0,
            units_per_iter: 0,
        };
        let start = Instant::now();
        for _ in 0..n {
            data = Datum {
                digest: 0,
                units_per_iter: 0,
            };
            for pos in [Position::LastRoot, Position::FirstRoot] {
                f.forest.move_subtree(first, pos).expect("live root");
                for _ in 0..k {
                    let seen = black_box(black_box(&f).read(how, false));
                    data.digest = Digest::add(data.digest, seen.digest);
                    data.units_per_iter += seen.units_per_iter;
                }
            }
            black_box(data);
        }
        Ok((data, start.elapsed()))
    }

    fn measure(&self, how: Reading, reverse: bool, n: usize) -> Result<(Datum, Duration)> {
        let mut data = Datum {
            units_per_iter: 0,
            digest: 0,
        };
        let start = Instant::now();
        for _ in 0..n {
            data = black_box(black_box(self).read(how, reverse));
        }
        Ok((data, start.elapsed()))
    }
}

impl Roots {
    pub(super) fn run(config: &BenchConfig, out: &mut Output) -> Result<()> {
        let input = config.inputs();
        let n = match (input.size.as_str(), input.items) {
            ("small", None) => 2048,
            ("smoke", None) => 64,
            _ => return Err(Error::other("fixed small/smoke inputs only")),
        };
        for &seed in &input.seeds {
            for &Case(id, shape, r, c) in if input.part == "root-protection" {
                EXTRA
            } else {
                CASES
            } {
                let n = match shape {
                    Shape::Singleton => 1,
                    Shape::Small => 2,
                    Shape::SixtyFour => 64,
                    _ => n,
                };
                if shape == Shape::Wide {
                    Self::one::<32>(config, out, Case(id, shape, r, c), n, seed)?;
                } else {
                    Self::one::<1>(config, out, Case(id, shape, r, c), n, seed)?;
                }
            }
        }
        Ok(())
    }

    fn one<const W: usize>(
        config: &BenchConfig,
        out: &mut Output,
        case: Case,
        n: usize,
        seed: u64,
    ) -> Result<()> {
        let Case(id, shape, r, c) = case;
        let input = config.inputs();
        let f = Fixture::<W>::new(n, seed, shape);
        let rev = c == Reading::Reverse;
        let expected = if let Shape::Mixed(k) = shape {
            f.mixed_expected(k)
        } else if c == Reading::Ids {
            Digest::collect(f.order.iter().map(|_| 1))
        } else if rev {
            Digest::collect(f.order.iter().rev().copied())
        } else {
            Digest::collect(f.order.iter().copied())
        };
        let w = Workload {
            id,
            lane: Stage::Timing,
            seed,
            items: n as u64,
            unit: "ns/root",
            setup: "prebuilt shared immutable forest; ordered noncommutative digest; no timed edits",
            allocator: "HostSystem",
            trace_digest: Digest::add(expected.digest, seed),
            expected,
            comparison: Comparison::Paired(if r == Reading::Upstream {
                "indextree-4.9.2"
            } else if r == Reading::Linked {
                "allocx-linked-single-lookup"
            } else if r == Reading::Ids {
                "allocx-id-only-control"
            } else {
                "allocx-roots-plus-get"
            }),
        };
        let measure = |how, n| match shape {
            Shape::Mixed(k) => Fixture::<W>::measure_mixed(n, f.order.len(), seed, k, how),
            _ => f.measure(how, rev, n),
        };
        match input.stage {
            Stage::Plan => out.plan(config, &w)?,
            Stage::Verify => {
                let baseline = measure(r, 1)?.0;
                if baseline.digest != expected.digest
                    || baseline.units_per_iter != expected.units_per_iter
                {
                    return Err(Error::other(format!("reference mismatch in {id}")));
                }
                out.check(&w, measure(c, 1)?.0)?;
            }
            Stage::Timing => out.execute_timed(config, &w, |n| measure(r, n), |n| measure(c, n))?,
            _ => return Err(Error::other("root entries supports timing only")),
        }
        Ok(())
    }
}
