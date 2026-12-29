//! Fixed-class page and directory workloads; see slab/README.md.

#[path = "slab/pool.rs"]
mod pool;
#[cfg(not(feature = "diagnostics"))]
#[path = "slab/refusal.rs"]
mod refusal;
#[cfg(not(feature = "diagnostics"))]
#[path = "slab/retention.rs"]
mod retention;
#[path = "slab/tracks.rs"]
mod tracks;

use std::{
    env,
    io::{Error, Result},
    process::ExitCode,
};

use allocx_bench::{BenchConfig, Output, Stage, pin_current_worker};
use pool::Pool;
use tracks::Tracks;

const LIMIT: usize = Pool::limit();

#[cfg(not(feature = "diagnostics"))]
use refusal::Refusals;
#[cfg(not(feature = "diagnostics"))]
use retention::Retention;

fn run() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("Use scripts/bench.py run -p allocx-slab --variant native --out <fresh-path>");
        return Ok(());
    };
    let input = config.inputs();
    if cfg!(any(feature = "diagnostic-events", feature = "inspect-ext")) {
        return Err(Error::other("use a registered Slab feature combination"));
    }
    if input.stage == Stage::Identity {
        if cfg!(feature = "diagnostics") {
            println!("1,allocx-slab,slab_ops,diagnostics,window-diagnostics");
        } else {
            println!("1,allocx-slab,slab_ops,native,window");
        }
        return Ok(());
    }
    if input.threads != 1
        || input.cpus.len() != 1
        || input.part != "all"
        || !input.params.is_empty()
    {
        return Err(Error::other(
            "Slab requires one CPU, part all, no parameters",
        ));
    }
    let pages = match (input.size.as_str(), input.items) {
        ("smoke", None) => 4,
        ("small", None) => LIMIT,
        ("custom", Some(n @ 2..=LIMIT)) => n,
        _ => return Err(Error::other("use smoke, small or 2..=32 pages")),
    };
    pin_current_worker(input.cpus[0])?;
    let mut out = Output::open(&config)?;
    for &seed in &input.seeds {
        Tracks::run(&config, &mut out, seed, pages)?;
        #[cfg(not(feature = "diagnostics"))]
        {
            Retention::run(&config, &mut out, seed, pages)?;
            Refusals::run(&config, &mut out, seed)?;
        }
    }
    out.finish()
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}
