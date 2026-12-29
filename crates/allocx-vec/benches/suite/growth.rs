//! Timing uses uninstrumented allocators. Replay the identical workload in
//! space with a request meter on allocx and capacity transitions on both sides.
//! std capacity is observable, not a proxy for unobserved system calls.

use std::{hint::black_box, io::Result};

use allocx_bench::{Comparison, Datum, Observation, Output, Stage, Workload};
use allocx_core::Release;
use allocx_vec::{GrantPolicy, Growth, ReservePolicy, Vec as AxVec};

use super::Run;
use crate::meter::Meter;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Build {
    Push,
    Reserved,
    Append,
    Exact,
    ThreeHalves,
}

impl Build {
    fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::Push => ("vec.push.v1", "push from empty"),
            Self::Reserved => ("vec.reserved.v1", "reserve exact n, then push"),
            Self::Append => (
                "vec.append.v1",
                "copy chunks of 32 from empty, default growth",
            ),
            Self::Exact => ("vec.exact.v1", "reserve exact for each copied chunk of 32"),
            Self::ThreeHalves => (
                "vec.three-halves.v1",
                "reserve 1.5x for each copied chunk of 32; std models it with reserve_exact",
            ),
        }
    }

    fn candidate<A: Release>(
        self,
        data: &[u32],
        allocator: A,
        mut inspect: impl FnMut(usize, usize),
    ) -> AxVec<u32, A> {
        let mut v = AxVec::new_in(allocator);
        if self == Self::Reserved {
            v.try_reserve_with(data.len(), ReservePolicy::exact())
                .expect("preallocate");
            inspect(0, v.usable_capacity());
        }
        if matches!(self, Self::Push | Self::Reserved) {
            for &item in data {
                v.try_push(item).expect("push");
                inspect(v.len(), v.usable_capacity());
            }
        } else {
            for chunk in data.chunks(32) {
                if self == Self::Exact {
                    v.try_reserve_with(chunk.len(), ReservePolicy::exact())
                        .expect("exact");
                } else if self == Self::ThreeHalves {
                    v.try_reserve_with(
                        chunk.len(),
                        ReservePolicy::new(Growth::ThreeHalves, GrantPolicy::Exact),
                    )
                    .expect("three halves");
                }
                v.try_extend_from_slice(chunk).expect("append");
                inspect(v.len(), v.usable_capacity());
            }
        }
        v
    }

    fn reference(self, data: &[u32], mut inspect: impl FnMut(usize, usize)) -> Vec<u32> {
        let mut v = Vec::new();
        if self == Self::Reserved {
            v.reserve_exact(data.len());
            inspect(0, v.capacity());
        }
        if matches!(self, Self::Push | Self::Reserved) {
            for &item in data {
                v.push(item);
                inspect(v.len(), v.capacity());
            }
        } else {
            for chunk in data.chunks(32) {
                if self == Self::Exact {
                    v.reserve_exact(chunk.len());
                } else if self == Self::ThreeHalves && v.len() + chunk.len() > v.capacity() {
                    let desired = (3 * v.capacity()).div_ceil(2).max(v.len() + chunk.len());
                    v.reserve_exact(desired - v.len());
                }
                v.extend_from_slice(chunk);
                inspect(v.len(), v.capacity());
            }
        }
        v
    }

    fn replay<A: Default + Release>(
        self,
        run: &Run<'_>,
        work: &Workload<'_>,
        out: &mut Output,
    ) -> Result<Datum> {
        let meter = Meter::<A>::new(run.native);
        let mut candidate = Changes::default();
        let mut reference = Changes::default();
        let allocx = self.candidate(run.data(), &meter, |n, cap| candidate.record(n, cap));
        let standard = self.reference(run.data(), |n, cap| reference.record(n, cap));
        Run::ensure(
            allocx.as_slice() == run.data() && standard == run.data(),
            "growth contents",
        )?;
        Run::ensure(
            meter.live() == allocx.requested_bytes(),
            "live bytes != capacity",
        )?;
        if matches!(self, Self::ThreeHalves | Self::Exact | Self::Reserved) {
            Run::ensure(
                candidate.0 == reference.0,
                "explicit growth capacity differs",
            )?;
        }
        let result = datum(allocx.as_slice());
        drop(allocx);
        meter.released()?;
        if run.stage() == Stage::Space {
            meter.report(out, work)?;
            candidate.emit(out, work, "candidate")?;
            reference.emit(out, work, "reference")?;
        }
        Ok(result)
    }
}

#[derive(Default)]
struct Changes(Vec<(usize, usize)>);

impl Changes {
    fn record(&mut self, len: usize, cap: usize) {
        if self.0.last().is_none_or(|&(_, old)| old != cap) {
            self.0.push((len, cap));
        }
    }

    fn emit(&self, out: &mut Output, work: &Workload<'_>, side: &str) -> Result<()> {
        for &(len, cap) in &self.0 {
            out.observation(
                work,
                side,
                Observation {
                    stage: "growth",
                    key: "capacity_at_length",
                    index: len as u64,
                    value: Some(cap as u128),
                    unit: "element",
                    quality: "exact",
                    reason: "",
                },
            )?;
        }
        Ok(())
    }
}

fn datum(data: &[u32]) -> Datum {
    Datum {
        units_per_iter: data.len() as u64,
        digest: Run::tag(data),
    }
}

fn repeat(n: usize, mut build: impl FnMut() -> Datum) -> Result<Datum> {
    Run::ensure(n != 0, "empty growth batch")?;
    let mut result = black_box(build());
    for _ in 1..n {
        result = black_box(build());
    }
    Ok(result)
}

impl Build {
    pub(super) fn run<A: Release + Default>(run: &Run<'_>, out: &mut Output) -> Result<()> {
        let (allocator, reference) = if run.native {
            ("System native prefix resize override", "std-native-realloc")
        } else {
            (
                "System default allocate-copy-release",
                "std-allocate-copy-release",
            )
        };
        for op in [
            Self::Push,
            Self::Reserved,
            Self::Append,
            Self::Exact,
            Self::ThreeHalves,
        ] {
            let (id, setup) = op.label();
            for lane in [Stage::Timing, Stage::Space] {
                let description = format!(
                    "u32; {setup}; includes construction and drop; capacity index is post-step length"
                );
                let work = Workload {
                    id,
                    lane,
                    seed: run.seed(),
                    items: run.data().len() as u64,
                    unit: "element",
                    setup: &description,
                    allocator,
                    trace_digest: run.trace(id),
                    expected: datum(run.data()),
                    comparison: Comparison::Paired(reference),
                };
                match run.stage() {
                    Stage::Plan => out.plan(run.config(), &work)?,
                    Stage::Verify => {
                        let d = if lane == Stage::Timing {
                            let v = op.candidate(run.data(), A::default(), |_, _| {});
                            let standard = op.reference(run.data(), |_, _| {});
                            Run::ensure(
                                v.as_slice() == run.data() && standard == run.data(),
                                "unmetered growth contents",
                            )?;
                            datum(v.as_slice())
                        } else {
                            op.replay::<A>(run, &work, out)?
                        };
                        out.check(&work, d)?;
                    }
                    Stage::Timing if lane == Stage::Timing => out.execute(
                        run.config(),
                        &work,
                        |n| {
                            repeat(n, || {
                                datum(black_box(
                                    op.reference(black_box(run.data()), |_, _| {}).as_slice(),
                                ))
                            })
                        },
                        |n| {
                            repeat(n, || {
                                datum(black_box(
                                    op.candidate(black_box(run.data()), A::default(), |_, _| {})
                                        .as_slice(),
                                ))
                            })
                        },
                    )?,
                    Stage::Space if lane == Stage::Space => {
                        op.replay::<A>(run, &work, out)?;
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}
