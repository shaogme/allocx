//! End-to-end allocation paths that cannot be observed at any one leaf.
//! See benches/README.md for the accounting cuts and the timed boundary.

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "integration_paths/resize.rs"]
mod resize;

use std::{
    env,
    io::{Error, Result},
};

use allocx_bench::BenchConfig;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use allocx_bench::{Stage, pin_current_worker};

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn run(config: &BenchConfig) -> Result<()> {
    use resize::Trace;

    if cfg!(any(
        feature = "diagnostic-events",
        feature = "inspect-ext",
        feature = "vm-diagnostics",
        feature = "panic-api"
    )) {
        return Err(Error::other("unexpected diagnostics or panic features"));
    }
    let inputs = config.inputs();
    if inputs.stage == Stage::Identity {
        println!("1,allocx,integration_paths,layered,linux-vm");
        return Ok(());
    }
    if inputs.part != "resize"
        || inputs.threads != 1
        || inputs.cpus.len() != 1
        || !inputs.params.is_empty()
        || !matches!(
            inputs.stage,
            Stage::Plan | Stage::Verify | Stage::Timing | Stage::Space | Stage::Failure
        )
    {
        return Err(Error::other("expected the single-worker resize suite"));
    }
    pin_current_worker(inputs.cpus[0])?;
    Trace::run(config)
}

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn run(_: &BenchConfig) -> Result<()> {
    Err(Error::other(
        "integration_paths requires native Linux x86_64 or aarch64 VM support",
    ))
}

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!(
            "Use scripts/bench.py run -p allocx --bench integration_paths --variant layered --part resize --out <fresh-directory>"
        );
        return Ok(());
    };
    run(&config)
}
