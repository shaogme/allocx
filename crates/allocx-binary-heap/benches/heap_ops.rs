//! Max-heap trajectories. Only pre-reserved push, in-place heapify and reads
//! share an operation and a storage contract with std. The growing heap uses
//! allocate/copy/release instead of native realloc; a transactional vector
//! transfer is not std's append of another heap. Both are absolute.
//!
//! For example: scripts/bench.py run -p allocx-binary-heap --bench heap_ops
//! --variant fallible --part all --size smoke --out /tmp/heap-smoke
//! Follow with scripts/bench.py verify --input /tmp/heap-smoke.

mod failure;
mod metrics;
mod trajectory;

use std::{
    env,
    io::{Error, Result},
};

use allocx_bench::{BenchConfig, Comparison, Output, Stage, Workload, pin_current_worker};

use failure::Refusal;
use metrics::{Comparisons, Meter};
use trajectory::{Case, Fixture};

fn run(case: &Case<'_>, config: &BenchConfig, out: &mut Output, id: &str, seed: u64) -> Result<()> {
    for lane in [Stage::Timing, Stage::Structure, Stage::Space] {
        let mut setup = case.op().setup(case.data().len());
        if lane == Stage::Structure {
            setup.push_str("; Ord-counting key wrapper, not timed or used for space");
        }
        let paired = case.op().paired() && lane != Stage::Space;
        let work = Workload {
            id,
            lane,
            seed,
            items: case.data().len() as u64,
            unit: case.op().units(case.data().len()).0,
            setup: &setup,
            allocator: "System default helper; space counts heap and batch requests only",
            trace_digest: Fixture::trace(id, case.data()),
            expected: case.expected(),
            comparison: if paired {
                Comparison::Paired("std-binary-heap")
            } else {
                Comparison::Absolute
            },
        };
        let stage = config.inputs().stage;
        match stage {
            Stage::Plan => out.plan(config, &work)?,
            Stage::Verify => {
                let datum = if lane == Stage::Space {
                    Meter::replay(case, &work, None)?
                } else if lane == Stage::Structure {
                    Comparisons::replay(case, &work, None)?
                } else {
                    if paired {
                        Fixture::ensure(
                            case.sample::<true>(1, true)?.0.digest == work.expected.digest,
                            "std result",
                        )?;
                    }
                    case.sample::<true>(1, false)?.0
                };
                out.check(&work, datum)?;
            }
            Stage::Timing if stage == lane => out.execute_timed(
                config,
                &work,
                |n| case.sample::<false>(n, true),
                |n| case.sample::<false>(n, false),
            )?,
            Stage::Space if stage == lane => {
                Meter::replay(case, &work, Some(out))?;
            }
            Stage::Structure if stage == lane => {
                Comparisons::replay(case, &work, Some(out))?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("Use python3 scripts/bench.py run -p allocx-binary-heap --out <fresh-directory>");
        return Ok(());
    };
    let args = config.inputs();
    Fixture::ensure(
        !cfg!(feature = "panic-api"),
        "fallible suite requires panic-api off",
    )?;
    if args.stage == Stage::Identity {
        println!("1,allocx-binary-heap,heap_ops,fallible,none");
        return Ok(());
    }
    Fixture::ensure(
        args.part == "all" && args.cpus.len() == 1 && args.threads == 1,
        "expected --part all and one CPU",
    )?;
    let n = match (args.size.as_str(), args.items) {
        ("smoke", None) => 256,
        ("small", None) => 4096,
        ("custom", Some(n @ 32..=262144)) => n,
        _ => return Err(Error::other("expected smoke, small or --items 32..262144")),
    };
    pin_current_worker(args.cpus[0])?;
    let mut out = Output::open(&config)?;
    for &seed in &args.seeds {
        let mut state = seed;
        let shuffled: Vec<_> = (0..n)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                state
            })
            .collect();
        let mut ascending = shuffled.clone();
        ascending.sort_unstable();
        let descending: Vec<_> = ascending.iter().copied().rev().collect();
        for (order, data) in [
            ("ascending", &ascending),
            ("descending", &descending),
            ("shuffled", &shuffled),
        ] {
            for (name, case) in Case::workloads(data, &descending) {
                run(
                    &case,
                    &config,
                    &mut out,
                    &format!("heap.{name}.{order}.v1"),
                    seed,
                )?;
            }
        }
        Refusal::run(&config, &mut out, &shuffled, seed)?;
    }
    out.finish()
}
