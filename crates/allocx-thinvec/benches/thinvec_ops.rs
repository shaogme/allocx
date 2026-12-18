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
    let Some(cfg) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("Use scripts/bench.py and thinvec_ops:direct");
        return Ok(());
    };
    let input = cfg.inputs();
    if input.stage == Stage::Identity {
        println!("1,allocx-thinvec,thinvec_ops,direct,none");
        return Ok(());
    }
    if input.cpus.len() != 1 || input.threads != 1 || !input.params.is_empty() {
        return Err(Error::other("single pinned worker, no params"));
    }
    pin_current_worker(input.cpus[0])?;
    let mut out = Output::open(&cfg)?;
    match input.part.as_str() {
        "timing" => Timing::run(&cfg, &mut out),
        "audit" => Audit::run(&cfg, &mut out),
        _ => Err(Error::other("unknown thinvec part")),
    }
}
