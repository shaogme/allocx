//! Public guard and stable allocator endpoints. These are not raw-lock benchmarks.
//! See README.md here for units, ownership and the independent counter build.

mod suite;

use std::{
    env,
    io::{Error, Result},
};

use allocx_bench::{BenchConfig, Output, Stage};
use suite::Job;

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("Use scripts/bench.py run -p allocx-sync --variant native --out <fresh-path>");
        return Ok(());
    };
    let inputs = config.inputs();
    if inputs.stage == Stage::Identity {
        if cfg!(feature = "inspect-ext") {
            println!("1,allocx-sync,sync_ops,profiled,profiled-wrappers");
        } else {
            println!("1,allocx-sync,sync_ops,native,wrappers");
        }
        return Ok(());
    }
    if inputs.part != "all"
        || !inputs.params.is_empty()
        || !(1..=64).contains(&inputs.threads)
        || inputs.cpus.len() != inputs.threads
    {
        return Err(Error::other(
            "expected all, 1..64 pinned workers and no parameters",
        ));
    }
    // Even the largest calibrated repetition count (2^28) fits u64:
    // 2^16 units x 64 workers x 255 per add x 64 adds x 2^28.
    let items = match (inputs.size.as_str(), inputs.items) {
        ("smoke", None) => 256,
        ("small", None) => 4096,
        ("custom", Some(n @ 1..=65536)) => n as u64,
        _ => {
            return Err(Error::other(
                "expected smoke, small or 1..65536 items per worker",
            ));
        }
    };
    let mut out = Output::open(&config)?;
    for &seed in &inputs.seeds {
        Job::run(&config, &mut out, items, seed)?;
    }
    out.finish()
}
