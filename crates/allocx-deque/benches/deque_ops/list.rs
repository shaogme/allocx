//! Node life cycles, refusal atomicity and same-domain moves.
//! The append denominator is two directed calls per reversible trajectory.
//! The midpoint splice denominator is one full insert-and-restore round trip.
//! Neither a range transfer nor its inverse is a public split_off operation.

use std::{
    alloc::Layout,
    collections::LinkedList as StdList,
    hint::black_box,
    io::{Error, Result},
    mem::MaybeUninit,
    num::NonZeroUsize,
    time::{Duration, Instant},
};

use allocx_arena::{Arena, Bump};
use allocx_bench::{BenchConfig, Comparison, Datum, Failure, HostSystem, Output, Stage};
use allocx_buffer::BufferSource;
use allocx_core::{AllocError, AllocRequest, Domain, DomainMember, Release, ReserveError};
use allocx_deque::{LinkedList, TransferError};
use allocx_testkit::{FaultInjectingAllocator, TracingAllocator};

use super::{
    Input,
    audit::{Audit, Counts},
    batches, datum, digest, require,
};

trait Chain {
    fn push(&mut self, front: bool, value: u64);

    fn pop(&mut self, front: bool) -> Option<u64>;

    fn elements(&self) -> impl DoubleEndedIterator<Item = &u64>;

    fn clear_all(&mut self);
}

impl<A: Release> Chain for LinkedList<u64, A> {
    fn push(&mut self, front: bool, value: u64) {
        if front {
            self.try_push_front(value)
        } else {
            self.try_push_back(value)
        }
        .expect("node allocation");
    }

    fn pop(&mut self, front: bool) -> Option<u64> {
        if front {
            self.pop_front()
        } else {
            self.pop_back()
        }
    }

    fn elements(&self) -> impl DoubleEndedIterator<Item = &u64> {
        self.iter()
    }

    fn clear_all(&mut self) {
        self.clear();
    }
}

impl Chain for StdList<u64> {
    fn push(&mut self, front: bool, value: u64) {
        if front {
            self.push_front(value)
        } else {
            self.push_back(value)
        }
    }

    fn pop(&mut self, front: bool) -> Option<u64> {
        if front {
            self.pop_front()
        } else {
            self.pop_back()
        }
    }

    fn elements(&self) -> impl DoubleEndedIterator<Item = &u64> {
        self.iter()
    }

    fn clear_all(&mut self) {
        self.clear();
    }
}

#[derive(Clone, Copy)]
enum Op {
    Push,
    Ends,
    Read,
    Clear,
}

impl Op {
    fn expected(self, input: &Input) -> Datum {
        let n = input.values.len();
        let values = input.values.iter().copied();
        match self {
            Self::Push | Self::Read => datum(n, digest(values)),
            Self::Ends => datum(2 * n, digest(values.rev())),
            Self::Clear => datum(1, digest([])),
        }
    }

    fn prepare<L: Chain>(self, mut list: L, input: &Input) -> L {
        if matches!(self, Self::Read | Self::Clear) {
            for &x in &input.values {
                list.push(false, x);
            }
        }
        list
    }

    fn apply(self, list: &mut impl Chain, input: &Input) -> Option<u64> {
        match self {
            Self::Push => {
                for &x in &input.values {
                    list.push(false, x);
                }
            }
            Self::Ends => {
                for (i, &x) in input.values.iter().enumerate() {
                    list.push(i % 2 == 0, x);
                }
                return Some(digest(
                    (0..input.values.len())
                        .rev()
                        .map(|i| list.pop(i % 2 == 0).expect("list removal")),
                ));
            }
            Self::Read => return Some(digest(list.elements().copied())),
            Self::Clear => list.clear_all(),
        }
        None
    }

    fn check(self, list: &impl Chain, result: Option<u64>, input: &Input) -> Result<Datum> {
        let expected: &[u64] = if matches!(self, Self::Ends | Self::Clear) {
            &[]
        } else {
            &input.values
        };
        check_values(list, expected)?;
        let checksum = result.unwrap_or_else(|| digest(list.elements().copied()));
        let plan = self.expected(input);
        require(checksum == plan.digest, "list checksum")?;
        Ok(Datum {
            units_per_iter: plan.units_per_iter,
            digest: checksum,
        })
    }

    fn sample<L: Chain>(
        self,
        input: &Input,
        reps: usize,
        new: impl Fn() -> L,
    ) -> Result<(Datum, Duration)> {
        batches(
            input.values.len(),
            reps,
            || self.prepare(new(), input),
            |list| self.apply(list, input),
            |list, result| self.check(list, result, input),
        )
    }

    fn inspect(self, input: &Input) -> Result<Audit> {
        let n = input.values.len();
        let trace = TracingAllocator::new(HostSystem, 2 * n).map_err(Error::other)?;
        let mut list = self.prepare(LinkedList::new_in(&trace), input);
        if matches!(self, Self::Read | Self::Clear) {
            check_values(&list, &input.values)?;
        }
        let before = Counts::read(&trace)?;
        let result = self.apply(&mut list, input);
        let after = Counts::read(&trace)?;
        after.verify_nodes(n)?;
        if matches!(self, Self::Read) {
            require(before == after, "list iteration changed allocator")?;
        }
        if matches!(self, Self::Ends | Self::Clear) {
            require(after.live() == 0, "removed nodes still live")?;
        }
        let result = self.check(&list, result, input)?;
        drop(list);
        Ok(Audit::new(before, after, Counts::read(&trace)?, result))
    }
}

fn check_values(list: &impl Chain, values: &[u64]) -> Result<()> {
    require(
        list.elements().eq(values) && list.elements().rev().eq(values.iter().rev()),
        "list links or contents differ",
    )
}

#[derive(Clone, Copy)]
enum Transfer {
    Append,
    ArenaAppend,
    ArenaSplice,
}

struct Pair<A: DomainMember> {
    src: LinkedList<u64, A>,
    dst: LinkedList<u64, A>,
}

impl Transfer {
    fn middle(self) -> bool {
        matches!(self, Self::ArenaSplice)
    }

    fn expected(self, input: &Input) -> Datum {
        let values = input.values.iter().copied();
        if self.middle() {
            datum(1, digest(values.chain(input.more.iter().copied())))
        } else {
            datum(2, digest(values))
        }
    }

    fn pair<A: DomainMember + Copy>(self, input: &Input, alloc: A) -> Pair<A> {
        let mut pair = Pair {
            src: LinkedList::new_in(alloc),
            dst: LinkedList::new_in(alloc),
        };
        for &x in &input.values {
            pair.src.push(false, x);
        }
        if self.middle() {
            for &x in &input.more {
                pair.dst.push(false, x);
            }
        }
        pair
    }

    fn sample<A: Release>(
        self,
        input: &Input,
        allocator: A,
        repetitions: usize,
    ) -> Result<(Datum, Duration)> {
        let root = Domain::new(allocator);
        let mut pair = self.pair(input, root.handle());
        let start = Instant::now();
        for _ in 0..repetitions {
            black_box(&mut pair).forward(self);
            black_box(&mut pair).restore(self, input.values.len());
        }
        let elapsed = start.elapsed();
        Ok((pair.check(self, input)?, elapsed))
    }

    fn inspect<A: Release>(self, input: &Input, allocator: A) -> Result<Audit> {
        let n = input.values.len();
        let count = if self.middle() { n * 2 } else { n };
        let trace = TracingAllocator::new(allocator, 2 * count).map_err(Error::other)?;
        let root = Domain::new(&trace);
        let mut pair = self.pair(input, root.handle());
        pair.check(self, input)?;
        let before = Counts::read(&trace)?;
        before.verify_nodes(count)?;
        pair.forward(self);
        require(pair.src.is_empty(), "transfer left source nonempty")?;
        let mut expected = if self.middle() {
            input.more.clone()
        } else {
            Vec::new()
        };
        let mid = expected.len() / 2;
        expected.splice(mid..mid, input.values.iter().copied());
        check_values(&pair.dst, &expected)?;
        pair.restore(self, n);
        let result = pair.check(self, input)?;
        let after = Counts::read(&trace)?;
        require(before == after, "node transfer called allocator")?;
        drop(pair);
        Ok(Audit::new(before, after, Counts::read(&trace)?, result))
    }
}

impl<A: DomainMember> Pair<A> {
    fn forward(&mut self, op: Transfer) {
        if op.middle() {
            self.dst
                .try_splice(self.dst.len() / 2, &mut self.src)
                .expect("insert");
        } else {
            self.dst.try_append(&mut self.src).expect("append");
        }
    }

    fn restore(&mut self, op: Transfer, n: usize) {
        if op.middle() {
            self.src
                .try_splice_range(0, &mut self.dst, n / 2..n / 2 + n)
                .expect("restore range");
        } else {
            self.src.try_append(&mut self.dst).expect("restore source");
        }
    }

    fn check(&self, op: Transfer, input: &Input) -> Result<Datum> {
        check_values(&self.src, &input.values)?;
        check_values(&self.dst, if op.middle() { &input.more } else { &[] })?;
        Ok(datum(
            if op.middle() { 1 } else { 2 },
            digest(self.src.iter().chain(self.dst.iter()).copied()),
        ))
    }
}

fn std_append(input: &Input, repetitions: usize) -> Result<(Datum, Duration)> {
    let mut pair = (StdList::new(), StdList::new());
    for &x in &input.values {
        pair.0.push_back(x);
    }
    let start = Instant::now();
    for _ in 0..repetitions {
        let (src, dst) = black_box(&mut pair);
        dst.append(src);
        let (src, dst) = black_box(&mut pair);
        src.append(dst);
    }
    let elapsed = start.elapsed();
    let (src, dst) = pair;
    check_values(&src, &input.values)?;
    check_values(&dst, &[])?;
    Ok((datum(2, digest(src.iter().copied())), elapsed))
}

fn with_arena<T>(
    input: &Input,
    run: impl FnOnce(Arena<BufferSource<'_>>) -> Result<T>,
) -> Result<T> {
    // Two lists, four 64-bit words/node plus alignment slack for the bump area.
    let size = 2 * input.values.len() * 4 * size_of::<u64>() + 128;
    let mut bytes = vec![MaybeUninit::uninit(); size];
    let request = AllocRequest::try_new(Layout::array::<u8>(size).map_err(Error::other)?)
        .map_err(Error::other)?;
    let arena = Arena::try_new_in(BufferSource::new(&mut bytes), request, Bump)
        .map_err(|_| Error::other("arena creation failed"))?;
    run(arena)
}

fn transfers(config: &BenchConfig, output: &mut Output, input: &Input) -> Result<()> {
    for (op, id) in [
        (Transfer::Append, "list.append"),
        (Transfer::ArenaAppend, "list.arena.append"),
        (Transfer::ArenaSplice, "list.arena.splice"),
    ] {
        let (setup, unit) = if op.middle() {
            (
                "two n-node lists; splice at n/2 + splice_range restore; one roundtrip",
                "roundtrip",
            )
        } else {
            (
                "n nodes to empty then back; two append calls per roundtrip",
                "call",
            )
        };
        let mut spec = input.spec(id, setup, unit, op.expected(input));
        let paired = matches!(op, Transfer::Append);
        if paired {
            spec.comparison = Comparison::Paired("std-LinkedList");
        } else {
            spec.allocator = "Arena-Bump-BufferSource";
        }
        let candidate = |reps| {
            if paired {
                op.sample(input, HostSystem, reps)
            } else {
                with_arena(input, |arena| op.sample(input, arena, reps))
            }
        };
        match config.inputs().stage {
            Stage::Plan => output.plan(config, &spec)?,
            Stage::Verify => {
                if paired {
                    std_append(input, 1)?;
                }
                output.check(&spec, candidate(1)?.0)?;
            }
            Stage::Timing => {
                output.execute_timed(config, &spec, |n| std_append(input, n), candidate)?
            }
            _ => {}
        }
        Audit::space(config, output, &spec, || {
            if paired {
                op.inspect(input, HostSystem)
            } else {
                with_arena(input, |arena| op.inspect(input, arena))
            }
        })?;
    }
    Ok(())
}

fn reject_extend(input: &Input) -> Result<Failure<'static>> {
    let prefix = input.values.len() / 2;
    let trace = TracingAllocator::new(
        FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(prefix + 1)),
        2 * prefix + 1,
    )
    .map_err(Error::other)?;
    let mut list = LinkedList::new_in(&trace);
    // Sample immediately before the failing item in one try_extend call.
    let mut pre_failure = None;
    let mut iter = input.values.iter().copied().enumerate().map(|(i, value)| {
        if i == prefix {
            pre_failure = Some(Counts::read(&trace));
        }
        value
    });
    let err = list
        .try_extend(&mut iter)
        .expect_err("node allocation must fail");
    let after = Counts::read(&trace)?;
    require(
        err.error() == ReserveError::Alloc(AllocError::exhausted())
            && err.into_value() == input.values[prefix]
            && iter.eq(input.values[prefix + 1..].iter().copied()),
        "extend did not preserve rejected item and tail",
    )?;
    let before = pre_failure.ok_or_else(|| Error::other("failed before prefix"))??;
    check_values(&list, &input.values[..prefix])?;
    let checksum = digest(list.iter().copied());
    drop(list);
    Counts::read(&trace)?.verify_drop(1)?;
    Ok(Failure {
        step: prefix as u64 + 1,
        cause: "node-exhausted",
        expected: true,
        completed: prefix as u64,
        returned: 1,
        live_before: before.live(),
        live_after: after.live(),
        digest: checksum,
    })
}

fn reject_domain(input: &Input) -> Result<Failure<'static>> {
    let trace = TracingAllocator::new(HostSystem, 4 * input.values.len()).map_err(Error::other)?;
    let left = Domain::new(&trace);
    let right = Domain::new(&trace);
    let mut src = LinkedList::new_in(left.handle());
    let mut dst = LinkedList::new_in(right.handle());
    src.try_extend(&mut input.values.iter().copied())
        .expect("source");
    dst.try_extend(&mut input.more.iter().copied())
        .expect("destination");
    let before = Counts::read(&trace)?;
    require(
        dst.try_append(&mut src) == Err(TransferError::DomainUnproven),
        "accepted unrelated domains",
    )?;
    let after = Counts::read(&trace)?;
    require(before == after, "refused transfer called allocator")?;
    check_values(&src, &input.values)?;
    check_values(&dst, &input.more)?;
    let checksum = digest(src.iter().chain(dst.iter()).copied());
    drop((src, dst));
    Counts::read(&trace)?.verify_drop(0)?;
    Ok(Failure {
        step: 1,
        cause: "domain-unproven",
        expected: true,
        completed: 0,
        returned: 0,
        live_before: before.live(),
        live_after: after.live(),
        digest: checksum,
    })
}

struct Case {
    op: Op,
    id: &'static str,
    setup: &'static str,
}

pub(super) struct Lists;

impl Lists {
    pub(super) fn run(config: &BenchConfig, output: &mut Output, input: &Input) -> Result<()> {
        for Case { op, id, setup } in [
            Case {
                op: Op::Push,
                id: "list.push",
                setup: "empty; n one-node pushes at back",
            },
            Case {
                op: Op::Ends,
                id: "list.ends",
                setup: "empty; alternate pushes then pop in reverse with fold",
            },
            Case {
                op: Op::Read,
                id: "list.iter",
                setup: "n nodes; forward fold",
            },
            Case {
                op: Op::Clear,
                id: "list.clear",
                setup: "n nodes; one clear including release",
            },
        ] {
            let unit = if matches!(op, Op::Read) {
                "item"
            } else {
                "call"
            };
            let mut spec = input.spec(id, setup, unit, op.expected(input));
            spec.comparison = Comparison::Paired("std-LinkedList");
            let candidate = |n| op.sample(input, n, || LinkedList::new_in(HostSystem));
            let reference = |n| op.sample(input, n, StdList::new);
            match config.inputs().stage {
                Stage::Plan => output.plan(config, &spec)?,
                Stage::Verify => {
                    reference(1)?;
                    output.check(&spec, candidate(1)?.0)?;
                }
                Stage::Timing => output.execute_timed(config, &spec, reference, candidate)?,
                _ => {}
            }
            Audit::space(config, output, &spec, || op.inspect(input))?;
        }
        transfers(config, output, input)?;
        let mut spec = input.spec(
            "list.reject.extend",
            "n/2 successful pushes then refuse next node; return item and preserve tail",
            "refusal",
            datum(
                1,
                digest(input.values[..input.values.len() / 2].iter().copied()),
            ),
        );
        spec.allocator = "FaultInjectingAllocator-HostSystem";
        Audit::failure(config, output, spec, || reject_extend(input))?;
        let spec = input.spec(
            "list.reject.domain",
            "two live anchors on the same endpoint; append must refuse",
            "refusal",
            datum(1, digest(input.values.iter().chain(&input.more).copied())),
        );
        Audit::failure(config, output, spec, || reject_domain(input))
    }
}
