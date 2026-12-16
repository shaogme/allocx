//! tree-v1 protocol, shared by the two ordered tree providers.

#[path = "trees/backend.rs"]
mod backend;
#[path = "trees/cases.rs"]
mod cases;
#[path = "trees/trace.rs"]
mod trace;

#[cfg(feature = "diagnostics")]
#[path = "trees/audit.rs"]
mod audit;
#[cfg(feature = "diagnostics")]
#[path = "trees/meter.rs"]
mod meter;

use std::{
    collections::{BTreeMap as StdMap, BTreeSet as StdSet},
    env,
    io::{Error, Result},
};

use allocx_bench::{BenchConfig, Comparison, Output, Stage, Workload, pin_current_worker};

use self::{
    backend::{TestMap, TestSet, Tree},
    cases::{Build, Case},
    trace::{Costly, Trace, Wide, Word},
};

const AUDIT: bool = cfg!(feature = "diagnostics");

fn family<K: Word, V: Word, A: Tree<K, V>, X: Tree<K, V>>(
    config: &BenchConfig,
    output: &mut Output,
    family: &str,
) -> Result<()> {
    let input = config.inputs();
    let cases = Case::select(&input.part, family);
    if cases.is_empty() {
        return Ok(());
    }
    let n = Case::items::<K, V, A, X>(config)?;
    for &seed in &input.seeds {
        for case in &cases {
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
                lane: Stage::Timing,
                seed,
                items: n as u64,
                unit,
                setup,
                allocator: "system",
                trace_digest: trace.digest(),
                expected,
                comparison: Comparison::Paired("std"),
            };
            #[cfg(feature = "diagnostics")]
            {
                audit::Audit::profile::<A, X>(config, output, &trace, spec)?;
                continue;
            }
            #[cfg(not(feature = "diagnostics"))]
            match input.stage {
                Stage::Plan => output.plan(config, &spec)?,
                Stage::Verify => output.check(&spec, trace.check::<X>()?)?,
                Stage::Timing => {
                    output.execute_timed(config, &spec, trace.runner::<A>(), trace.runner::<X>())?
                }
                _ => return Err(Error::other("timing variant requires timing lane")),
            }
        }
    }
    Ok(())
}

pub(super) struct Suite;

impl Suite {
    pub(super) fn run(package: &str, target: &str) -> Result<()> {
        let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
            println!(
                "Run python3 scripts/bench.py run -p {package} --bench {target} --variant timing --part all --out <fresh-directory>"
            );
            return Ok(());
        };
        let input = config.inputs();
        if cfg!(feature = "panic-api") {
            return Err(Error::other("tree-v1 requires panic-api off"));
        }
        if input.stage == Stage::Identity {
            let variant = if AUDIT { "audit" } else { "timing" };
            println!("1,{package},{target},{variant},none");
            return Ok(());
        }
        if input.threads != 1
            || input.cpus.len() != 1
            || !input.params.is_empty()
            || !matches!(input.part.as_str(), "standard" | "layout" | "all")
            || (AUDIT && input.part != "all")
        {
            return Err(Error::other("invalid tree-v1 input"));
        }
        pin_current_worker(input.cpus[0])?;
        let mut output = Output::open(&config)?;
        macro_rules! map {
            ($name:literal, $k:ty, $v:ty) => {
                family::<$k, $v, StdMap<$k, $v>, TestMap<$k, $v>>(&config, &mut output, $name)?
            };
        }
        macro_rules! set {
            ($name:literal, $k:ty) => {
                family::<$k, (), StdSet<$k>, TestSet<$k>>(&config, &mut output, $name)?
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
