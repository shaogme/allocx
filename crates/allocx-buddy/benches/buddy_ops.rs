//! Hosted Buddy benchmarks. See buddy/README.md for the measurement boundaries.

#[path = "buddy/pool.rs"]
mod pool;
#[cfg(not(feature = "diagnostics"))]
#[path = "buddy/refusal.rs"]
mod refusal;
#[path = "buddy/retention.rs"]
mod retention;
#[cfg(not(feature = "diagnostics"))]
#[path = "buddy/timing.rs"]
mod timing;

use std::{
    env,
    io::{Error, Result},
    process::ExitCode,
};

use allocx_bench::{BenchConfig, Output, Stage, pin_current_worker};
use pool::Pool;
use retention::Trace;

const LEAVES: usize = Pool::leaves_per_page();

#[cfg(not(feature = "diagnostics"))]
use refusal::Refusals;
#[cfg(not(feature = "diagnostics"))]
use timing::Op;

fn run() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!(
            "Use scripts/bench.py run -p allocx-buddy --bench buddy_ops --variant native --out <fresh-path>"
        );
        return Ok(());
    };
    let input = config.inputs();
    if input.stage == Stage::Identity {
        if cfg!(feature = "diagnostics") {
            println!("1,allocx-buddy,buddy_ops,diagnostics,diagnostics");
        } else {
            println!("1,allocx-buddy,buddy_ops,native,none");
        }
        return Ok(());
    }
    let leaves = match (input.size.as_str(), input.items) {
        ("smoke", None) => 8,
        ("small", None) => LEAVES,
        ("custom", Some(n @ 1..=LEAVES)) => n,
        _ => {
            return Err(Error::other(
                "Buddy requires smoke, small or 1..=256 leaves",
            ));
        }
    };
    if input.part != "all"
        || input.threads != 1
        || input.cpus.len() != 1
        || !input.params.is_empty()
    {
        return Err(Error::other(
            "Buddy requires part all, one CPU, no extra parameters",
        ));
    }
    pin_current_worker(input.cpus[0])?;
    let mut output = Output::open(&config)?;
    for &seed in &input.seeds {
        let trace = Trace::new(seed, leaves);
        #[cfg(not(feature = "diagnostics"))]
        {
            Op::run(&config, &mut output, seed, trace.order())?;
            Refusals::run(&config, &mut output, seed)?;
        }
        trace.run(&config, &mut output, seed)?;
    }
    output.finish()
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
