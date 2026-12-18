//! Matched logical traces; raw byte order and allocator policies are explicit.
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
        println!("Use scripts/bench.py with allocx-bitvec/bitvec_ops:packed");
        return Ok(());
    };
    let input = config.inputs();
    if input.stage == Stage::Identity {
        println!("1,allocx-bitvec,bitvec_ops,packed,none");
        return Ok(());
    }
    if input.threads != 1 || input.cpus.len() != 1 || !input.params.is_empty() {
        return Err(Error::other("one CPU, no params"));
    }
    pin_current_worker(input.cpus[0])?;
    let mut output = Output::open(&config)?;
    match input.part.as_str() {
        "timing" => Timing::run(&config, &mut output),
        "audit" => Audit::run(&config, &mut output),
        _ => Err(Error::other("unknown part")),
    }
}
