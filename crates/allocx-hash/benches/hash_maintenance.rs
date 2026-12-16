//! Historical protocol audits live in their own diagnostics + tpht-chained build.
//! No subprocesses, controller flags of our own, or instrumented throughput numbers.
#[path = "suite/measurements.rs"]
mod measurements;
#[path = "suite/rehash.rs"]
mod rehash;
#[path = "suite/replay.rs"]
mod replay;

use allocx_bench::{BenchConfig, Output, Stage, pin_current_worker};
use std::{
    env,
    io::{Error, Result},
};

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!(
            "Use scripts/bench.py run -p allocx-hash --bench hash_maintenance --variant historical"
        );
        return Ok(());
    };
    if cfg!(any(
        feature = "simd",
        feature = "panic-api",
        feature = "diagnostic-events",
        feature = "inspect-ext"
    )) {
        return Err(Error::other(
            "historical audits require only diagnostics,tpht-chained",
        ));
    }
    let args = config.inputs();
    if args.stage == Stage::Identity {
        println!("1,allocx-hash,hash_maintenance,historical,swiss-c975-c95");
        return Ok(());
    }
    if args.part != "maintenance"
        || args.threads != 1
        || args.cpus.len() != 1
        || !args.params.is_empty()
        || args.items.is_some()
        || args.memory_bytes.is_some_and(|n| n < (32 << 20))
        || !matches!(args.stage, Stage::Plan | Stage::Verify | Stage::Metrics)
    {
        return Err(Error::other(
            "fixed maintenance geometry; requires one CPU, >=32MiB, no --items",
        ));
    }
    pin_current_worker(args.cpus[0])?;
    let mut out = Output::open(&config)?;
    for &seed in &args.seeds {
        rehash::Rehash::run(&config, &mut out, seed);
        replay::Replay::run(&config, &mut out, seed);
    }
    out.finish()
}
