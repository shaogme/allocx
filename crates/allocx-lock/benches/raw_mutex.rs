//! Native raw-lock operations, distinct from deterministic queue scheduling.
//! See README.md alongside the bench for workload, sizing and timing boundaries.

mod adapter;
#[cfg(not(feature = "bench-instrumentation"))]
mod native;
#[cfg(feature = "bench-instrumentation")]
mod queue;

use std::{
    env,
    io::{Error, Result},
    process::ExitCode,
};

use allocx_bench::{BenchConfig, Output, Stage};
use allocx_lock::{FifoRawMutex, RawMutex};

#[cfg(not(feature = "bench-instrumentation"))]
use native::Suite;
#[cfg(feature = "bench-instrumentation")]
use queue::Suite;

fn run() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!(
            "Use scripts/bench.py run -p allocx-lock --variant native --part solo --out <fresh-path>"
        );
        return Ok(());
    };
    let input = config.inputs();
    if cfg!(feature = "diagnostic-events")
        || !cfg!(all(
            target_os = "linux",
            not(target_vendor = "unikraft"),
            not(target_family = "wasm"),
            any(target_env = "gnu", target_env = "musl")
        ))
    {
        return Err(Error::other(
            "requires Linux GNU/musl without diagnostic-events",
        ));
    }
    if input.stage == Stage::Identity {
        if cfg!(feature = "bench-instrumentation") {
            println!("1,allocx-lock,raw_mutex,instrumented,bench-instrumentation");
        } else {
            println!("1,allocx-lock,raw_mutex,native,none");
        }
        return Ok(());
    }
    if !input.params.is_empty() || input.threads != input.cpus.len() || input.threads > 64 {
        return Err(Error::other("expected 1..=64 pinned workers and no params"));
    }
    let suite = Suite::new(&config)?;
    let mut output = Output::open(&config)?;
    for &seed in &input.seeds {
        suite.run::<RawMutex>(&mut output, seed)?;
        suite.run::<FifoRawMutex>(&mut output, seed)?;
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
