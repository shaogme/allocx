//! Consume the exact same tree-v1 case builder, backend and runner.
//! None of the case generators or lookup loops are reimplemented here.

#[path = "../../allocx-bench/benches/trees/backend.rs"]
mod backend;
#[path = "../../allocx-bench/benches/trees/cases.rs"]
mod cases;
mod counters;
#[path = "../../allocx-bench/benches/trees/trace.rs"]
mod trace;

use std::{
    collections::{BTreeMap as StdMap, BTreeSet as StdSet},
    io::{Error, Result},
};

use allocx_bench::{
    BenchConfig, Comparison, Datum, Observation, Output, Stage, Workload, pin_current_worker,
};

use self::{
    backend::{TestMap, TestSet, Tree},
    cases::{Build, Case, Op},
    counters::{Event, Reading},
    trace::{Costly, Trace, Wide, Word},
};

fn check(expected: Datum, observed: Datum) -> Result<()> {
    if observed.units_per_iter != expected.units_per_iter || observed.digest != expected.digest {
        return Err(Error::other("PMU rail diverged from lookup oracle"));
    }
    Ok(())
}

fn observe<K: Word, V: Word, T: Tree<K, V>>(
    trace: &Trace<K, V>,
    output: &mut Output,
    spec: &Workload<'_>,
    side: &str,
) -> Result<()> {
    // For immutable Op::Lookup the runner owns an already built tree.
    // Warm the keys, then measure one complete trace per event. Keep
    // checking, CSV writing, fixture construction and drop outside.
    let mut run = trace.runner::<T>();
    check(spec.expected, run(1)?.0)?;
    for event in Event::ALL {
        let reading = event.measure(|| run(1).map(|(datum, _)| datum))?;
        let (value, reason) = match reading {
            #[cfg(all(
                target_os = "linux",
                target_arch = "x86_64",
                target_pointer_width = "64"
            ))]
            Reading::Count(count, observed) => {
                check(spec.expected, observed)?;
                (Some(u128::from(count)), String::new())
            }
            Reading::Unsupported(reason) => (None, reason),
        };
        output.observation(
            spec,
            side,
            Observation {
                stage: "user-lookup",
                key: event.name(),
                index: 0,
                value,
                unit: "event",
                quality: "sampled",
                reason: &reason,
            },
        )?;
    }
    Ok(())
}

fn family<K: Word, V: Word, A: Tree<K, V>, X: Tree<K, V>>(
    config: &BenchConfig,
    output: &mut Output,
    family: &str,
) -> Result<()> {
    let n = Case::items::<K, V, A, X>(config)?;
    let cases = Case::select("all", family);
    for &seed in &config.inputs().seeds {
        for case in &cases {
            if !matches!(case.op(), Op::Lookup(_, _)) {
                continue;
            }
            let trace = Trace::<K, V>::new(case, n, seed);
            let spec = Workload {
                id: case.id(),
                lane: Stage::Pmu,
                seed,
                items: n as u64,
                unit: case.op().units(n).0,
                setup: match case.order() {
                    Build::Ascending => "per-item ascending; setup and drop excluded",
                    Build::Random => "per-item Fisher-Yates; setup and drop excluded",
                    Build::Reverse => "per-item descending; setup and drop excluded",
                },
                allocator: "system",
                trace_digest: trace.digest(),
                expected: trace.check::<A>()?,
                comparison: Comparison::Paired("std"),
            };
            match config.inputs().stage {
                Stage::Plan => output.plan(config, &spec)?,
                Stage::Verify => output.check(&spec, trace.check::<X>()?)?,
                Stage::Pmu => {
                    observe::<K, V, A>(&trace, output, &spec, "reference")?;
                    observe::<K, V, X>(&trace, output, &spec, "candidate")?;
                }
                _ => return Err(Error::other("expected pmu lane")),
            }
        }
    }
    Ok(())
}

pub(super) struct Pmu;

impl Pmu {
    pub(super) fn run(config: &BenchConfig) -> Result<()> {
        let input = config.inputs();
        if input.threads != 1
            || input.cpus.len() != 1
            || !input.params.is_empty()
            || input.part != "all"
        {
            return Err(Error::other("invalid B+ PMU input"));
        }
        pin_current_worker(input.cpus[0])?;
        let mut output = Output::open(config)?;
        macro_rules! map {
            ($name:literal, $k:ty, $v:ty) => {
                family::<$k, $v, StdMap<$k, $v>, TestMap<$k, $v>>(config, &mut output, $name)?
            };
        }
        macro_rules! set {
            ($name:literal, $k:ty) => {
                family::<$k, (), StdSet<$k>, TestSet<$k>>(config, &mut output, $name)?
            };
        }
        map!("standard-map", u32, u32);
        set!("standard-set", u32);
        map!("costly-ord-map", Costly, Wide);
        map!("layout-map-k4-v4", u32, u32);
        map!("layout-map-k4-v32", u32, Wide);
        map!("layout-map-k32-v4", Wide, u32);
        map!("layout-map-k32-v32", Wide, Wide);
        set!("layout-set-k4", u32);
        set!("layout-set-k32", Wide);
        output.finish()
    }
}
