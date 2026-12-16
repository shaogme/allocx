//! Fixed-backing contention, ownership and pressure. See sharding/README.md.

#[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
#[path = "sharding/capacity.rs"]
mod capacity;
#[path = "sharding/load.rs"]
mod load;
#[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
#[path = "sharding/meter.rs"]
mod meter;
#[path = "sharding/pool.rs"]
mod pool;

use std::{
    env,
    io::{Error, Result},
};

use allocx_bench::{BenchConfig, Output, Stage};
use load::Trace;

#[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
use capacity::Pressure;

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!(
            "Run with scripts/bench.py run -p allocx-shard --variant native --part local --out <fresh-path>"
        );
        return Ok(());
    };
    let inputs = config.inputs();
    if cfg!(all(feature = "inspect-ext", not(feature = "owner-table"))) {
        return Err(Error::other("unregistered instrumented build"));
    }
    if inputs.stage == Stage::Identity {
        if cfg!(feature = "inspect-ext") {
            println!("1,allocx-shard,sharding,capacity,counted-pools");
        } else if cfg!(feature = "owner-table") {
            println!("1,allocx-shard,sharding,owner-table,owner-directory");
        } else {
            println!("1,allocx-shard,sharding,native,windows");
        }
        return Ok(());
    }
    if inputs.cpus.len() != inputs.threads {
        return Err(Error::other("one allowed CPU per worker required"));
    }
    let mut out = Output::open(&config)?;
    for &seed in &inputs.seeds {
        #[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
        if cfg!(feature = "inspect-ext") {
            Pressure::survey(&config, &mut out, seed)?;
            continue;
        }
        Trace::survey(&config, &mut out, seed)?;
    }
    out.finish()
}
