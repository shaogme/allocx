use std::{
    hint::black_box,
    io::{Error, Result},
    time::{Duration, Instant},
};

use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload};

use super::backend::{Digest, Direct, Reference, Tree};

pub(super) struct Timing;

type Check = Result<(Datum, Duration)>;

#[derive(Clone, Copy)]
enum Shape {
    Roots,
    Chain,
    Star,
    Binary,
}

#[derive(Clone, Copy)]
enum Case {
    Build(Shape, bool),
    Roots(usize),
    Preorder(Shape),
    Events,
    Children,
    Lookup,
    Reorder,
    Move(usize, usize),
    Reject,
    Promote(bool),
    Erase(Shape),
    Clear,
}

const CASES: [Case; 19] = [
    Case::Build(Shape::Star, true),
    Case::Build(Shape::Chain, true),
    Case::Build(Shape::Binary, false),
    Case::Roots(1),
    Case::Roots(100),
    Case::Preorder(Shape::Binary),
    Case::Preorder(Shape::Star),
    Case::Events,
    Case::Children,
    Case::Lookup,
    Case::Reorder,
    Case::Move(1, 1),
    Case::Move(1, 256),
    Case::Move(256, 256),
    Case::Reject,
    Case::Promote(false),
    Case::Promote(true),
    Case::Erase(Shape::Chain),
    Case::Clear,
];

struct Trace {
    case: Case,
    seed: u64,
    len: usize,
}

impl Shape {
    fn parent(self, n: usize) -> Option<usize> {
        let previous = n.checked_sub(1)?;
        match self {
            Self::Roots => None,
            Self::Chain => Some(previous),
            Self::Star => Some(0),
            Self::Binary => Some(previous / 2),
        }
    }
}

impl Case {
    fn id(self) -> &'static str {
        match self {
            Self::Build(Shape::Star, _) => "indextree.build-star",
            Self::Build(Shape::Chain, _) => "indextree.build-chain",
            Self::Build(..) => "indextree.build-growth",
            Self::Roots(1) => "indextree.roots-dense",
            Self::Roots(_) => "indextree.roots-sparse",
            Self::Preorder(Shape::Star) => "indextree.preorder-wide-value",
            Self::Preorder(_) => "indextree.preorder-binary",
            Self::Events => "indextree.events-binary",
            Self::Children => "indextree.children-star",
            Self::Lookup => "indextree.lookup-mixed",
            Self::Reorder => "indextree.move-same-parent",
            Self::Move(_, 1) => "indextree.move-leaf",
            Self::Move(1, _) => "indextree.move-shallow-subtree",
            Self::Move(..) => "indextree.move-deep-subtree",
            Self::Reject => "indextree.reject-cycle",
            Self::Promote(true) => "indextree.promote-wide",
            Self::Promote(false) => "indextree.promote-single",
            Self::Erase(_) => "indextree.erase-chain",
            Self::Clear => "indextree.clear",
        }
    }

    fn setup(self) -> &'static str {
        match self {
            Self::Build(_, true) => {
                "include leaf insertion; reserve outside time, including key ledger outside allocation"
            }
            Self::Build(_, false) => {
                "empty binary tree; time append and allocate/copy, exclude teardown"
            }
            Self::Roots(1) => "all slots live, root order matches insertion",
            Self::Roots(_) => {
                "only every 100th root kept; sparse historical arena; root order matches insertion"
            }
            Self::Preorder(Shape::Star) => "prebuilt star with 256-byte values",
            Self::Preorder(_) | Self::Events => "prebuilt binary tree, no timed allocations",
            Self::Children => "prebuilt star, visit direct children only",
            Self::Lookup => {
                "prebuilt roots; alternating live and stale keys; stale slots not reused"
            }
            Self::Reorder => "swap the first two children repeatedly; every edit changes order",
            Self::Move(..) => "move the same subtree between prebuilt parents at configured depths",
            Self::Reject => "reject moving the chain's root into its leaf; topology unchanged",
            Self::Promote(true) => {
                "replace one child with its wide list, verify at its precise position"
            }
            Self::Promote(false) => "replace one child with its sole child; no timed allocation",
            Self::Erase(_) => "erase a chain next to an untouched root with no timed allocation",
            Self::Clear => "erase all roots and preserve generations; no semantic comparator",
        }
    }

    fn unit(self) -> &'static str {
        match self {
            Self::Build(..) => "leaf-insertion",
            Self::Roots(_) | Self::Preorder(_) | Self::Children => "live-node-visited",
            Self::Lookup => "lookup",
            Self::Events => "node-event",
            Self::Reorder | Self::Move(..) => "move",
            Self::Reject => "rejected-move",
            Self::Promote(_) => "removed-node",
            Self::Erase(_) | Self::Clear => "erased-node",
        }
    }

    fn comparison(self) -> Comparison {
        if matches!(self, Self::Clear) {
            Comparison::Absolute
        } else {
            Comparison::Paired("indextree-4.9.2")
        }
    }
}

impl Trace {
    fn value(&self, index: usize) -> u64 {
        (index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ self.seed
    }

    fn walk_binary(&self, index: usize, events: bool, out: &mut Vec<u64>) {
        if index < self.len {
            let value = self.value(index);
            out.push(value);
            self.walk_binary(index * 2 + 1, events, out);
            self.walk_binary(index * 2 + 2, events, out);
            if events {
                out.push(value ^ Digest::exit());
            }
        }
    }

    fn expected(&self) -> Datum {
        let end = self.len;
        match self.case {
            Case::Build(..) | Case::Preorder(Shape::Star) => {
                Digest::collect((0..end).map(|i| self.value(i)))
            }
            Case::Roots(skip) => Digest::collect((0..end).step_by(skip).map(|i| self.value(i))),
            Case::Preorder(_) | Case::Events => {
                let mut values = Vec::new();
                self.walk_binary(0, matches!(self.case, Case::Events), &mut values);
                Digest::collect(values.into_iter())
            }
            Case::Children => Digest::collect((1..end).map(|i| self.value(i))),
            Case::Lookup => {
                Digest::collect((0..end).map(|i| if i % 2 == 0 { self.value(i) } else { 0 }))
            }
            Case::Reorder => Datum {
                units_per_iter: end as u64,
                digest: Digest::add(self.value(1), self.value(2)),
            },
            Case::Move(..) => Datum {
                units_per_iter: end as u64,
                digest: Digest::add(self.value(0), self.value(2)),
            },
            Case::Reject => Datum {
                units_per_iter: end as u64,
                digest: self.value(0),
            },
            Case::Promote(wide) => {
                let count = if wide { end - 4 } else { 1 };
                let values = [self.value(1)]
                    .into_iter()
                    .chain((4..4 + count).map(|i| self.value(i)))
                    .chain([self.value(3)]);
                Datum {
                    units_per_iter: 1,
                    digest: Digest::add(Digest::collect(values).digest, self.value(2)),
                }
            }
            Case::Erase(_) => Datum {
                units_per_iter: end as u64,
                digest: self.value(end),
            },
            Case::Clear => Datum {
                units_per_iter: end as u64,
                digest: 0,
            },
        }
    }

    fn fill<const W: usize, B: Tree<W>>(
        &self,
        table: &mut B,
        keys: &mut Vec<B::Key>,
        shape: Shape,
    ) {
        for i in 0..self.len {
            let parent = shape.parent(i).map(|n| keys[n]);
            keys.push(table.push(parent, black_box([self.value(i); W])));
        }
    }

    fn build<const W: usize, B: Tree<W>>(&self, n: usize, shape: Shape, reserve: bool) -> Check {
        let mut elapsed = Duration::ZERO;
        let mut data = self.expected();
        let mut keys = Vec::with_capacity(self.len);
        for _ in 0..n {
            keys.clear();
            let mut table = B::with_capacity(if reserve { self.len } else { 0 });
            let start = Instant::now();
            self.fill(&mut table, &mut keys, shape);
            elapsed += start.elapsed();
            data = Digest::collect(keys.iter().map(|&id| table.get(id).expect("built node")));
            for (i, &key) in keys.iter().enumerate() {
                if table.parent(key) != shape.parent(i).map(|n| keys[n]) {
                    return Err(Error::other("built node had the wrong parent"));
                }
            }
        }
        Ok((data, elapsed))
    }

    fn read<const W: usize, B: Tree<W>>(&self, n: usize) -> Check {
        let mut table = B::with_capacity(self.len);
        let mut keys = Vec::with_capacity(self.len);
        let shape = match self.case {
            Case::Preorder(shape) => shape,
            Case::Children => Shape::Star,
            Case::Events => Shape::Binary,
            _ => Shape::Roots,
        };
        self.fill(&mut table, &mut keys, shape);
        let spacing = match self.case {
            Case::Lookup => 2,
            Case::Roots(spacing) => spacing,
            _ => 1,
        };
        if spacing > 1 {
            for (i, &key) in keys.iter().enumerate() {
                if i % spacing != 0 {
                    table.erase(key);
                }
            }
        }
        let mut data = self.expected();
        let start = Instant::now();
        for _ in 0..n {
            let table = black_box(&table);
            data = black_box(match self.case {
                Case::Roots(_) => table.roots(),
                Case::Preorder(_) => table.preorder(keys[0]),
                Case::Events => table.events(keys[0]),
                Case::Children => table.children(keys[0]),
                Case::Lookup => {
                    Digest::collect(keys.iter().map(|&id| table.get(black_box(id)).unwrap_or(0)))
                }
                _ => return Err(Error::other("not a read case")),
            });
        }
        Ok((data, start.elapsed()))
    }

    fn moves<const W: usize, B: Tree<W>>(&self, n: usize) -> Check {
        let mut table = B::with_capacity(self.len);
        let a = table.push(None, [self.value(0); W]);
        let (mut work, mut elapsed) = (self.expected(), Duration::ZERO);
        match self.case {
            Case::Reorder => {
                let x = table.push(Some(a), [self.value(1); W]);
                let y = table.push(Some(a), [self.value(2); W]);
                let start = Instant::now();
                for _ in 0..n {
                    for i in 0..self.len {
                        let (moving, other) = if i % 2 == 0 { (y, x) } else { (x, y) };
                        table.move_before(black_box(moving), black_box(other));
                    }
                }
                elapsed += start.elapsed();
                work.digest = table.children(a).digest;
            }
            Case::Move(depth, width) => {
                let mut b = table.push(None, [self.value(1); W]);
                let subject = table.push(Some(a), [self.value(2); W]);
                for i in 1..depth {
                    b = table.push(Some(b), [self.value(i + 4); W]);
                }
                for i in 1..width {
                    table.push(Some(subject), [self.value(i + depth + 4); W]);
                }
                let start = Instant::now();
                for _ in 0..n {
                    for i in 0..self.len {
                        let parent = if i % 2 == 0 { b } else { a };
                        if !table.move_last(black_box(subject), black_box(parent)) {
                            return Err(Error::other("unexpected cycle"));
                        }
                    }
                }
                elapsed += start.elapsed();
                work.digest = Digest::add(
                    table
                        .get(table.parent(subject).expect("valid fixture operation"))
                        .expect("valid fixture operation"),
                    table.get(subject).expect("valid fixture operation"),
                );
                if table.preorder(subject).units_per_iter != width as u64 {
                    return Err(Error::other("changed moved subtree cardinality"));
                }
            }
            Case::Reject => {
                let mut leaf = a;
                for i in 1..self.len {
                    leaf = table.push(Some(leaf), [self.value(i); W]);
                }
                let start = Instant::now();
                for _ in 0..n {
                    for _ in 0..self.len {
                        if table.move_last(black_box(a), black_box(leaf)) {
                            return Err(Error::other("cycle was not rejected"));
                        }
                    }
                }
                elapsed += start.elapsed();
                if table.parent(a).is_some() || table.preorder(a).units_per_iter != self.len as u64
                {
                    return Err(Error::other("cycle rejection changed topology"));
                }
                work.digest = table.get(a).expect("valid fixture operation");
            }
            _ => return Err(Error::other("not a movement case")),
        }
        Ok((work, elapsed))
    }

    fn destructive<const W: usize, B: Tree<W>>(&self, n: usize) -> Check {
        let mut data = self.expected();
        let mut elapsed = Duration::ZERO;
        let mut keys = Vec::with_capacity(self.len);
        for _ in 0..n {
            keys.clear();
            let mut table = B::with_capacity(self.len + 1);
            match self.case {
                Case::Promote(wide) => {
                    let root = table.push(None, [self.value(0); W]);
                    table.push(Some(root), [self.value(1); W]);
                    let middle = table.push(Some(root), [self.value(2); W]);
                    table.push(Some(root), [self.value(3); W]);
                    let count = if wide { self.len - 4 } else { 1 };
                    for i in 4..4 + count {
                        table.push(Some(middle), [self.value(i); W]);
                    }
                    let start = Instant::now();
                    let removed = table.promote(black_box(middle));
                    elapsed += start.elapsed();
                    let remaining = table.children(root);
                    if remaining.units_per_iter != (2 + count) as u64 || table.get(middle).is_some()
                    {
                        return Err(Error::other("promote must replace exactly one child"));
                    }
                    data.digest = Digest::add(remaining.digest, removed);
                }
                Case::Erase(shape) => {
                    self.fill(&mut table, &mut keys, shape);
                    table.push(None, [self.value(self.len); W]);
                    let start = Instant::now();
                    table.erase(black_box(keys[0]));
                    elapsed += start.elapsed();
                    let survivors = table.roots();
                    if survivors.units_per_iter != 1
                        || keys.iter().any(|&key| table.get(key).is_some())
                    {
                        return Err(Error::other("erase did not match its subtree boundary"));
                    }
                    data.digest = survivors.digest;
                }
                Case::Clear => {
                    self.fill(&mut table, &mut keys, Shape::Roots);
                    let start = Instant::now();
                    table.clear();
                    elapsed += start.elapsed();
                    data.digest = table.roots().digest;
                    if keys.iter().any(|&id| table.get(id).is_some()) {
                        return Err(Error::other("clear left a live key"));
                    }
                }
                _ => return Err(Error::other("not a destructive case")),
            }
        }
        Ok((data, elapsed))
    }

    fn measure<const W: usize, B: Tree<W>>(&self, n: usize) -> Check {
        match self.case {
            Case::Build(shape, reserve) => self.build::<W, B>(n, shape, reserve),
            Case::Roots(_) | Case::Preorder(_) | Case::Events | Case::Children | Case::Lookup => {
                self.read::<W, B>(n)
            }
            Case::Reorder | Case::Move(..) | Case::Reject => self.moves::<W, B>(n),
            Case::Promote(_) | Case::Erase(_) | Case::Clear => self.destructive::<W, B>(n),
        }
    }

    fn candidate(&self, n: usize) -> Check {
        if matches!(self.case, Case::Preorder(Shape::Star)) {
            self.measure::<32, Direct<32>>(n)
        } else {
            self.measure::<1, Direct<1>>(n)
        }
    }

    fn reference(&self, n: usize) -> Check {
        if matches!(self.case, Case::Preorder(Shape::Star)) {
            self.measure::<32, Reference<32>>(n)
        } else {
            self.measure::<1, Reference<1>>(n)
        }
    }
}

impl Timing {
    pub(super) fn run(config: &BenchConfig, output: &mut Output) -> Result<()> {
        let input = config.inputs();
        let len = match (input.size.as_str(), input.items) {
            ("smoke", None) => 64,
            ("small", None) => 2048,
            _ => return Err(Error::other("use the fixed smoke or small size")),
        };
        for &seed in &input.seeds {
            for case in CASES {
                let trace = Trace { case, seed, len };
                let work = Workload {
                    id: case.id(),
                    lane: Stage::Timing,
                    seed,
                    items: len as u64,
                    unit: case.unit(),
                    setup: case.setup(),
                    allocator: "System with allocate/copy/release; u64 logical values",
                    trace_digest: case
                        .id()
                        .bytes()
                        .fold(trace.value(len), |h, b| Digest::add(h, u64::from(b))),
                    expected: trace.expected(),
                    comparison: case.comparison(),
                };
                match input.stage {
                    Stage::Plan => output.plan(config, &work)?,
                    Stage::Verify => {
                        if matches!(work.comparison, Comparison::Paired(_)) {
                            let reference = trace.reference(1)?.0;
                            if reference.digest != work.expected.digest
                                || reference.units_per_iter != work.expected.units_per_iter
                            {
                                return Err(Error::other(format!(
                                    "upstream mismatched {}",
                                    work.id
                                )));
                            }
                        }
                        output.check(&work, trace.candidate(1)?.0)?;
                    }
                    Stage::Timing => output.execute_timed(
                        config,
                        &work,
                        |n| trace.reference(n),
                        |n| trace.candidate(n),
                    )?,
                    _ => return Err(Error::other("unsupported indextree timing lane")),
                }
            }
        }
        Ok(())
    }
}
