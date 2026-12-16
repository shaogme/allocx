//! tree-v1 protocol, shared by the two ordered tree providers.

mod audit;
mod backend;
mod cases;
mod meter;
mod trace;

pub use self::{
    backend::{Shape, Tree},
    meter::Meter,
    trace::Word,
};

use std::{
    collections::{BTreeMap as StdMap, BTreeSet as StdSet},
    env,
    io::{Error, Result},
    time::Duration,
};

use crate::{BenchConfig, Comparison, Datum, Output, Stage, Workload, pin_current_worker};

use self::{
    audit::Audit,
    cases::{Build, Case, Op},
    trace::{Costly, Trace, Wide},
};

/// Selected by the leaf executable, never by a shared dependency feature.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Compare equivalent operations against std.
    Timing,
    /// Observe memory, shape and refusal, with a metered global allocator.
    Audit,
    /// Replay only the lookup subset with the provider's PMU hooks.
    Pmu,
}

/// Per-executable bindings; the shared harness has no dependency on either tree.
pub trait Provider {
    /// Map for a given key and payload.
    type Map<K: Word, V: Word>: Tree<K, V>;
    /// Set for a given key.
    type Set<K: Word>: Tree<K, ()>;

    /// Lane implemented by this executable.
    const MODE: Mode;

    /// Observe a complete lookup trace outside the timing protocol.
    fn observe(
        _run: impl FnMut(usize) -> Result<(Datum, Duration)>,
        _output: &mut Output,
        _spec: &Workload<'_>,
        _side: &str,
    ) -> Result<()> {
        Err(Error::other("no PMU provider"))
    }
}

fn family<P: Provider, K: Word, V: Word, A: Tree<K, V>, X: Tree<K, V>>(
    config: &BenchConfig,
    output: &mut Output,
    family: &str,
) -> Result<()> {
    let input = config.inputs();
    let cases = Case::select(&input.part, family, P::MODE == Mode::Audit);
    if cases.is_empty() {
        return Ok(());
    }
    let n = Case::items::<K, V, A, X>(config)?;
    for &seed in &input.seeds {
        for case in &cases {
            if P::MODE == Mode::Pmu && !matches!(case.op(), Op::Lookup(_, _)) {
                continue;
            }
            let trace = Trace::<K, V>::new(case, n, seed);
            let setup = match case.order() {
                Build::Ascending => "per-item ascending; setup and drop excluded",
                Build::Random => "per-item Fisher-Yates; setup and drop excluded",
                Build::Reverse => "per-item descending; setup and drop excluded",
            };
            let (unit, _) = case.op().units(n);
            let expected = trace.check::<A>()?;
            let spec = Workload {
                id: case.id(),
                lane: if P::MODE == Mode::Pmu {
                    Stage::Pmu
                } else {
                    Stage::Timing
                },
                seed,
                items: n as u64,
                unit,
                setup,
                allocator: "system",
                trace_digest: trace.digest(),
                expected,
                comparison: Comparison::Paired("std"),
            };
            if P::MODE == Mode::Audit {
                Audit::profile::<A, X>(config, output, &trace, spec)?;
                continue;
            }
            match input.stage {
                Stage::Plan => output.plan(config, &spec)?,
                Stage::Verify => output.check(&spec, trace.check::<X>()?)?,
                Stage::Pmu if P::MODE == Mode::Pmu => {
                    P::observe(trace.runner::<A>(), output, &spec, "reference")?;
                    P::observe(trace.runner::<X>(), output, &spec, "candidate")?;
                }
                Stage::Timing if P::MODE == Mode::Timing => {
                    output.execute_timed(config, &spec, trace.runner::<A>(), trace.runner::<X>())?
                }
                _ => return Err(Error::other("invalid lane for tree-v1 provider")),
            }
        }
    }
    Ok(())
}

/// Entry point shared by repository-only tree benchmarks.
pub struct Suite;

impl Suite {
    /// Validate provider features, prepare the deterministic matrix and run it.
    pub fn run<P: Provider>(package: &str, target: &str, compatible: bool) -> Result<()> {
        let variant = match P::MODE {
            Mode::Timing => "timing",
            Mode::Audit => "audit",
            Mode::Pmu => "pmu",
        };
        let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
            println!(
                "Run python3 scripts/bench.py run -p {package} --bench {target} --variant {variant} --part all --out <fresh-directory>"
            );
            return Ok(());
        };
        let input = config.inputs();
        if !compatible {
            return Err(Error::other("unsupported feature combination for tree-v1"));
        }
        if input.stage == Stage::Identity {
            println!("1,{package},{target},{variant},none");
            return Ok(());
        }
        if input.threads != 1
            || input.cpus.len() != 1
            || !input.params.is_empty()
            || !matches!(input.part.as_str(), "standard" | "layout" | "all")
            || (P::MODE != Mode::Timing && input.part != "all")
        {
            return Err(Error::other("invalid tree-v1 input"));
        }
        pin_current_worker(input.cpus[0])?;
        let mut output = Output::open(&config)?;
        macro_rules! map {
            ($name:literal, $k:ty, $v:ty) => {
                family::<P, $k, $v, StdMap<$k, $v>, P::Map<$k, $v>>(&config, &mut output, $name)?
            };
        }
        macro_rules! set {
            ($name:literal, $k:ty) => {
                family::<P, $k, (), StdSet<$k>, P::Set<$k>>(&config, &mut output, $name)?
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
