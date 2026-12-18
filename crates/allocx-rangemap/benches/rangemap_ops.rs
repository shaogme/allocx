//! Paired interval workloads; audit instrumentation stays out of timing.

mod audit;
mod keyed;
mod timing;

use std::{
    env,
    io::{Error, Result},
};

use allocx_bench::{BenchConfig, Output, Stage, pin_current_worker};

use audit::Audit;
use keyed::Keyed;
use timing::Timing;

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("Use scripts/bench.py with allocx-rangemap/rangemap_ops:compare");
        return Ok(());
    };
    let input = config.inputs();
    if input.stage == Stage::Identity {
        println!("1,allocx-rangemap,rangemap_ops,compare,none");
        return Ok(());
    }
    if input.threads != 1 || input.cpus.len() != 1 || !input.params.is_empty() {
        return Err(Error::other(
            "rangemap requires one pinned worker and no parameters",
        ));
    }
    pin_current_worker(input.cpus[0])?;
    let mut output = Output::open(&config)?;
    match input.part.as_str() {
        "all" => {
            if matches!(input.stage, Stage::Plan | Stage::Verify | Stage::Timing) {
                Timing::run(&config, &mut output)?;
                Keyed::run(&config, &mut output)?;
            }
            if !matches!(input.stage, Stage::Timing) {
                Audit::run(&config, &mut output)?;
            }
            Ok(())
        }
        "timing" => {
            Timing::run(&config, &mut output)?;
            Keyed::run(&config, &mut output)
        }
        "audit" => Audit::run(&config, &mut output),
        _ => Err(Error::other("unknown rangemap benchmark part")),
    }
}
