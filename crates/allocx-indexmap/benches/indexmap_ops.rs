mod audit;
mod maintenance;
mod timing;

use allocx_bench::{BenchConfig, Output, Stage, pin_current_worker};
use audit::Audit;
use maintenance::Maintenance;
use std::{
    env,
    io::{Error, Result},
};
use timing::Timing;

#[cfg(all(feature = "simd", target_arch = "x86_64"))]
use {
    allocx_simd::{Backend, Block16},
    std::is_x86_feature_detected,
};

fn identity() -> Result<(&'static str, &'static str)> {
    if !cfg!(feature = "simd") {
        return Ok(("ordered", "none"));
    }
    #[cfg(all(feature = "simd", target_arch = "x86_64"))]
    if Block16::backend() == Backend::Sse2 && is_x86_feature_detected!("sse2") {
        return Ok(("ordered-sse2", "swiss-sse2"));
    }
    Err(Error::other(
        "ordered-sse2 needs a compiled and available x86_64 SSE2 control group",
    ))
}

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("Use scripts/bench.py with allocx-indexmap/indexmap_ops:ordered");
        return Ok(());
    };
    let (variant, capability) = identity()?;
    let inputs = config.inputs();
    if inputs.stage == Stage::Identity {
        println!("1,allocx-indexmap,indexmap_ops,{variant},{capability}");
        return Ok(());
    }
    if inputs.threads != 1 || inputs.cpus.len() != 1 || !inputs.params.is_empty() {
        return Err(Error::other(
            "IndexMap benchmark needs one worker, no parameters",
        ));
    }
    pin_current_worker(inputs.cpus[0])?;
    let mut out = Output::open(&config)?;
    match inputs.part.as_str() {
        "timing" => Timing::run(&config, &mut out),
        "audit" => Audit::run(&config, &mut out),
        "maintenance" => Maintenance::run(&config, &mut out),
        _ => Err(Error::other("unknown IndexMap benchmark part")),
    }
}
