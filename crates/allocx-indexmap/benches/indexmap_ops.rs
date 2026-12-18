mod audit;
mod timing;

use allocx_bench::{BenchConfig, Output, Stage, pin_current_worker};
use audit::Audit;
use std::{
    env,
    io::{Error, Result},
};
use timing::Timing;

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("Use scripts/bench.py with allocx-indexmap/indexmap_ops:ordered");
        return Ok(());
    };
    let inputs = config.inputs();
    if inputs.stage == Stage::Identity {
        println!("1,allocx-indexmap,indexmap_ops,ordered,none");
        return Ok(());
    }
    if inputs.threads != 1 || inputs.cpus.len() != 1 || !inputs.params.is_empty() {
        return Err(Error::other(
            "IndexMap benchmark needs one worker, no parameters",
        ));
    }
    pin_current_worker(inputs.cpus[0])?;
    let mut out = Output::open(&config)?;
    match inputs.part.as_str() {
        "timing" => Timing::run(&config, &mut out),
        "audit" => Audit::run(&config, &mut out),
        _ => Err(Error::other("unknown IndexMap benchmark part")),
    }
}
