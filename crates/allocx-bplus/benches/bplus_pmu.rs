//! Separate non-timing lane for the tree-v1 lookups.
//! See README.md for the counter window and unsupported-event policy.

#[cfg(not(feature = "diagnostics"))]
mod lookup;

use std::{
    env,
    io::{Error, Result},
};

use allocx_bench::{BenchConfig, Stage};

#[cfg(not(feature = "diagnostics"))]
use allocx_bplus::{BPlusTreeMap as Map, BPlusTreeSet as Set, InsertOutcome, SetInsertOutcome};

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!(
            "Use scripts/bench.py run -p allocx-bplus --bench bplus_pmu --variant pmu --part all --out <fresh-directory>"
        );
        return Ok(());
    };
    if cfg!(any(feature = "diagnostics", feature = "panic-api")) {
        return Err(Error::other(
            "B+ PMU requires diagnostics and panic-api off",
        ));
    }
    if config.inputs().stage == Stage::Identity {
        println!("1,allocx-bplus,bplus_pmu,pmu,none");
        return Ok(());
    }
    #[cfg(not(feature = "diagnostics"))]
    return lookup::Pmu::run(&config);

    #[cfg(feature = "diagnostics")]
    Err(Error::other("B+ PMU cannot use instrumented trees"))
}
