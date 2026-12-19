//! Build each variant separately: changing just the label cannot switch Swiss probes.
mod workloads;
use allocx_bench::{BenchConfig, Output, Stage, pin_current_worker};
use std::{
    env,
    io::{Error, Result},
};

use workloads::Track;

fn main() -> Result<()> {
    let Some(cfg) = BenchConfig::parse(env::args_os().skip(1))? else {
        return Ok(());
    };
    let i = cfg.inputs();
    let v = if cfg!(feature = "bench-swiss-simd") {
        "qualified"
    } else {
        "portable"
    };
    if i.stage == Stage::Identity {
        println!("1,allocx-hasher,hasher_ops,{v},{v}");
        return Ok(());
    }
    if i.threads != 1 || i.cpus.len() != 1 || i.items.is_some() {
        return Err(Error::other(
            "single pinned worker; use predeclared workloads",
        ));
    }
    pin_current_worker(i.cpus[0])?;
    if i.params
        .get("probe")
        .is_some_and(|v| v == "qualified-cpuid")
    {
        #[cfg(all(feature = "simd", target_arch = "x86_64"))]
        {
            use allocx_simd::{Engine, HostProbe};
            // SAFETY: this explicit CLI option, never an environment or default, is the
            // operator's assertion of LocalCpuid's process-wide ISA/OS stability and
            // permission contract. The runner pinned this single worker before probing.
            unsafe { Engine::initialize_on_qualified_host(HostProbe::LocalCpuid) }.map_err(
                |_| Error::other("host qualification unavailable or previously initialized"),
            )?;
        }
        #[cfg(not(all(feature = "simd", target_arch = "x86_64")))]
        return Err(Error::other(
            "qualified x86 host probe requires x86_64 and simd",
        ));
    }
    let mut out = Output::open(&cfg)?;
    for &seed in &i.seeds {
        Track::run(&cfg, &mut out, seed)?;
    }
    out.finish()
}
