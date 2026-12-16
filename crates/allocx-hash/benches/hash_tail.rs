//! One actual operation per absolute sample, with setup and cleanup outside its span.
//! Independent std samples are not paired ratios. This slice observes a fixed position
//! (first rotation / last natural insertion), not percentiles of a full churn run.
#[cfg(not(any(feature = "diagnostics", feature = "panic-api")))]
#[path = "suite/adapters.rs"]
mod adapters;
#[cfg(not(any(feature = "diagnostics", feature = "panic-api")))]
#[path = "suite/runner.rs"]
mod runner;
#[cfg(not(any(feature = "diagnostics", feature = "panic-api")))]
#[path = "suite/tail.rs"]
mod tail;
#[cfg(not(any(feature = "diagnostics", feature = "panic-api")))]
#[path = "suite/traces.rs"]
mod traces;

use std::io::Result;

#[cfg(any(feature = "diagnostics", feature = "panic-api"))]
use allocx_bench::BenchConfig;
#[cfg(any(feature = "diagnostics", feature = "panic-api"))]
use std::{env, io::Error};

#[cfg(not(any(feature = "diagnostics", feature = "panic-api")))]
fn main() -> Result<()> {
    runner::Runner::run("hash_tail", "", tail::Tail::run)
}

#[cfg(any(feature = "diagnostics", feature = "panic-api"))]
fn main() -> Result<()> {
    if BenchConfig::parse(env::args_os().skip(1))?.is_some() {
        return Err(Error::other("tail samples require a pure hash build"));
    }
    Ok(())
}
