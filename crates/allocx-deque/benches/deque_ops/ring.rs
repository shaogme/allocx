//! u64 ring. A wrapped fixture is built from both ends, never by measuring
//! repeated calls on the already contiguous result. A quarter means the head
//! moves to floor(n/4), not that n/4 values are added in the timed operation.

use std::{
    collections::VecDeque as StdRing,
    hint::black_box,
    io::{Error, Result},
    num::NonZeroUsize,
    ptr::from_ref,
    time::{Duration, Instant},
};

use allocx_bench::{BenchConfig, Comparison, Datum, Failure, HostSystem, Output, Stage};
use allocx_core::{AllocError, Release, ReserveError};
use allocx_deque::VecDeque;
use allocx_testkit::{FaultInjectingAllocator, TracingAllocator};

use super::{
    Input,
    audit::{Audit, Counts},
    batches, datum, digest, require,
};

trait Ring {
    fn capacity(&self) -> usize;

    fn push(&mut self, front: bool, value: u64);

    fn pop(&mut self, front: bool) -> Option<u64>;

    fn contiguous(&mut self) -> &mut [u64];

    fn elements(&self) -> impl Iterator<Item = &u64>;
}

impl<A: Release> Ring for VecDeque<u64, A> {
    fn capacity(&self) -> usize {
        self.usable_capacity()
    }

    fn push(&mut self, front: bool, value: u64) {
        if front {
            self.try_push_front(value)
        } else {
            self.try_push_back(value)
        }
        .expect("ring allocation");
    }

    fn pop(&mut self, front: bool) -> Option<u64> {
        if front {
            self.pop_front()
        } else {
            self.pop_back()
        }
    }

    fn contiguous(&mut self) -> &mut [u64] {
        self.make_contiguous()
    }

    fn elements(&self) -> impl Iterator<Item = &u64> {
        self.iter()
    }
}

impl Ring for StdRing<u64> {
    fn capacity(&self) -> usize {
        self.capacity()
    }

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

    fn contiguous(&mut self) -> &mut [u64] {
        self.make_contiguous()
    }

    fn elements(&self) -> impl Iterator<Item = &u64> {
        self.iter()
    }
}

#[derive(Clone, Copy)]
enum Op {
    Grow { front: bool },
    Ends,
    Read,
    Wrap(usize),
    Plain,
    Dense,
    Gap,
}

impl Op {
    fn capacity(self, n: usize) -> usize {
        match self {
            Self::Grow { .. } => 0,
            Self::Gap => 2 * n,
            _ => n,
        }
    }

    fn first(self, n: usize) -> usize {
        match self {
            Self::Wrap(quarter) => n - n * quarter / 4,
            Self::Read | Self::Dense | Self::Gap => n / 2,
            _ => 0,
        }
    }

    fn units(self, n: usize) -> usize {
        match self {
            Self::Ends => 2 * n,
            Self::Grow { .. } | Self::Read => n,
            _ => 1,
        }
    }

    fn expected(self, input: &Input) -> Datum {
        let items = input.values.iter().copied();
        let checksum = match self {
            Self::Grow { front: true } | Self::Ends => digest(items.rev()),
            Self::Wrap(_) => digest(items.chain([input.more[0]])),
            _ => digest(items),
        };
        datum(self.units(input.values.len()), checksum)
    }

    fn prepare<R: Ring>(self, mut ring: R, input: &Input) -> R {
        let values = &input.values;
        assert_eq!(
            ring.capacity(),
            self.capacity(values.len()),
            "mismatched fixture capacity"
        );
        if !matches!(self, Self::Grow { .. } | Self::Ends) {
            let (a, b) = values.split_at(self.first(values.len()));
            for &x in a.iter().rev() {
                ring.push(true, x);
            }
            for &x in b {
                ring.push(false, x);
            }
        }
        ring
    }

    fn check_setup(self, ring: &impl Ring, input: &Input) -> Result<()> {
        let n = input.values.len();
        if matches!(self, Self::Grow { .. } | Self::Ends) {
            return require(ring.elements().next().is_none(), "initial ring not empty");
        }
        require(ring.elements().eq(&input.values), "initial order")?;
        // Verify the physical split by observation, without dereferencing raw pointers.
        let mut previous = None;
        let mut split = 0;
        for (index, value) in ring.elements().enumerate() {
            let addr = from_ref(value).addr();
            if previous.is_some_and(|prev| prev > addr) {
                require(split == 0, "multiple wraps")?;
                split = index;
            }
            previous = Some(addr);
        }
        require(
            split == self.first(n),
            "fixture failed to wrap at requested offset",
        )
    }

    fn apply(self, ring: &mut impl Ring, input: &Input) -> Option<u64> {
        match self {
            Self::Grow { front } => {
                for &value in &input.values {
                    ring.push(front, value);
                }
            }
            Self::Ends => {
                for (i, &x) in input.values.iter().enumerate() {
                    ring.push(i % 2 == 0, x);
                }
                return Some(digest(
                    (0..input.values.len())
                        .rev()
                        .map(|i| ring.pop(i % 2 == 0).expect("ring removal")),
                ));
            }
            Self::Read => return Some(digest(ring.elements().copied())),
            Self::Wrap(_) => ring.push(false, input.more[0]),
            Self::Plain | Self::Dense | Self::Gap => {
                let slice = ring.contiguous();
                return Some(slice[0] ^ slice[slice.len() - 1]);
            }
        }
        None
    }

    fn check(self, ring: &impl Ring, result: Option<u64>, input: &Input) -> Result<Datum> {
        let n = input.values.len();
        let valid = match self {
            Self::Grow { front: true } => ring.elements().eq(input.values.iter().rev()),
            Self::Wrap(_) => ring
                .elements()
                .eq(input.values.iter().chain(&input.more[..1])),
            Self::Ends => ring.elements().next().is_none() && ring.capacity() == n,
            Self::Plain | Self::Dense | Self::Gap => {
                ring.elements().eq(&input.values)
                    && ring.capacity() == self.capacity(n)
                    && result == Some(input.values[0] ^ input.values[n - 1])
                    && ring.elements().map(|x| from_ref(x).addr()).is_sorted()
            }
            _ => ring.elements().eq(&input.values),
        };
        require(valid, "ring postcondition")?;
        let checksum = if matches!(self, Self::Read | Self::Ends) {
            result.ok_or_else(|| Error::other("missing ring checksum"))?
        } else {
            digest(ring.elements().copied())
        };
        let actual = datum(self.units(n), checksum);
        require(
            actual.digest == self.expected(input).digest,
            "ring contents",
        )?;
        Ok(actual)
    }

    fn sample<R: Ring>(
        self,
        input: &Input,
        reps: usize,
        new: impl Fn(usize) -> R,
    ) -> Result<(Datum, Duration)> {
        let n = input.values.len();
        if matches!(self, Self::Plain | Self::Read) {
            // These trajectories preserve both logical and physical preconditions.
            let mut ring = self.prepare(new(self.capacity(n)), input);
            let mut last = None;
            let start = Instant::now();
            for _ in 0..reps {
                last = black_box(self.apply(black_box(&mut ring), input));
            }
            let elapsed = start.elapsed();
            return Ok((self.check(&ring, last, input)?, elapsed));
        }
        batches(
            n,
            reps,
            || self.prepare(new(self.capacity(n)), input),
            |ring| self.apply(ring, input),
            |ring, result| self.check(ring, result, input),
        )
    }

    fn verify(self, input: &Input, ring: impl Ring) -> Result<Datum> {
        let mut ring = self.prepare(ring, input);
        self.check_setup(&ring, input)?;
        let result = self.apply(&mut ring, input);
        let actual = self.check(&ring, result, input)?;
        if matches!(self, Self::Plain | Self::Dense | Self::Gap) {
            require(
                ring.contiguous() == input.values,
                "contiguous slice differs",
            )?;
        }
        Ok(actual)
    }

    fn inspect(self, input: &Input) -> Result<Audit> {
        let trace = TracingAllocator::new(HostSystem, 64).map_err(Error::other)?;
        let cap = self.capacity(input.values.len());
        let ring = VecDeque::try_with_capacity_in(cap, &trace).map_err(Error::other)?;
        let mut ring = self.prepare(ring, input);
        self.check_setup(&ring, input)?;
        let before = Counts::read(&trace)?;
        let result = self.apply(&mut ring, input);
        let after = Counts::read(&trace)?;
        let result = self.check(&ring, result, input)?;
        match self {
            Self::Grow { .. } => {}
            Self::Wrap(_) => after.verify_growth()?,
            _ => require(before == after, "unexpected allocation activity")?,
        }
        drop(ring);
        Ok(Audit::new(before, after, Counts::read(&trace)?, result))
    }
}

fn rejected(input: &Input) -> Result<Failure<'static>> {
    let trace = TracingAllocator::new(
        FaultInjectingAllocator::new(HostSystem, NonZeroUsize::new(2)),
        4,
    )
    .map_err(Error::other)?;
    let ring = VecDeque::try_with_capacity_in(input.values.len(), &trace).map_err(Error::other)?;
    let mut ring = Op::Wrap(2).prepare(ring, input);
    Op::Wrap(2).check_setup(&ring, input)?;
    let before = Counts::read(&trace)?;
    let error = ring
        .try_push_back(input.more[0])
        .expect_err("wrapped resize must fail");
    let after = Counts::read(&trace)?;
    after.verify_growth()?;
    require(
        error.error() == ReserveError::Alloc(AllocError::exhausted())
            && error.into_value() == input.more[0]
            && ring.capacity() == input.values.len(),
        "growth did not return the rejected item",
    )?;
    Op::Wrap(2).check_setup(&ring, input)?;
    let checksum = digest(ring.iter().copied());
    drop(ring);
    Counts::read(&trace)?.verify_drop(1)?;
    Ok(Failure {
        step: 1,
        cause: "resize-exhausted",
        expected: true,
        completed: 0,
        returned: 1,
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

pub(super) struct Rings;

impl Rings {
    pub(super) fn run(config: &BenchConfig, output: &mut Output, input: &Input) -> Result<()> {
        let n = input.values.len();
        for Case { op, id, setup } in [
            Case {
                op: Op::Grow { front: false },
                id: "ring.grow.back",
                setup: "empty; n push_back with growth",
            },
            Case {
                op: Op::Grow { front: true },
                id: "ring.grow.front",
                setup: "empty; n push_front with growth",
            },
            Case {
                op: Op::Ends,
                id: "ring.reserved.ends",
                setup: "reserve n outside; push alternating ends then pop in reverse with fold",
            },
            Case {
                op: Op::Read,
                id: "ring.iter.wrapped",
                setup: "full wrapped at n/2; fold in logical order",
            },
            Case {
                op: Op::Wrap(1),
                id: "ring.grow.wrap25",
                setup: "full head at n/4; one growing push_back",
            },
            Case {
                op: Op::Wrap(2),
                id: "ring.grow.wrap50",
                setup: "full head at n/2; one growing push_back",
            },
            Case {
                op: Op::Wrap(3),
                id: "ring.grow.wrap75",
                setup: "full head at 3n/4; one growing push_back",
            },
            Case {
                op: Op::Plain,
                id: "ring.contiguous.plain",
                setup: "full linear; one make_contiguous with endpoint read",
            },
            Case {
                op: Op::Dense,
                id: "ring.contiguous.dense",
                setup: "full wrapped; one make_contiguous with endpoint read",
            },
            Case {
                op: Op::Gap,
                id: "ring.contiguous.gap",
                setup: "wrapped, capacity 2n; one make_contiguous with endpoint read",
            },
        ] {
            let unit = if matches!(op, Op::Read) {
                "item"
            } else {
                "call"
            };
            let mut spec = input.spec(id, setup, unit, op.expected(input));
            // The standard deque can use native realloc. Do not report its ratio
            // against the two-range / allocate-copy-release fallback.
            if !matches!(op, Op::Grow { .. } | Op::Wrap(_)) {
                spec.comparison = Comparison::Paired("std-VecDeque");
            }
            let new = |cap| VecDeque::try_with_capacity_in(cap, HostSystem).expect("capacity");
            match config.inputs().stage {
                Stage::Plan => output.plan(config, &spec)?,
                Stage::Verify => {
                    op.verify(input, StdRing::with_capacity(op.capacity(n)))?;
                    output.check(&spec, op.verify(input, new(op.capacity(n)))?)?;
                }
                Stage::Timing => output.execute_timed(
                    config,
                    &spec,
                    |reps| op.sample(input, reps, StdRing::with_capacity),
                    |reps| op.sample(input, reps, new),
                )?,
                _ => {}
            }
            Audit::space(config, output, &spec, || op.inspect(input))?;
        }
        let mut spec = input.spec(
            "ring.reject.growth",
            "full wrapped; refuse first resize, retain order and capacity",
            "call",
            datum(1, digest(input.values.iter().copied())),
        );
        spec.allocator = "FaultInjectingAllocator-HostSystem";
        Audit::failure(config, output, spec, || rejected(input))
    }
}
