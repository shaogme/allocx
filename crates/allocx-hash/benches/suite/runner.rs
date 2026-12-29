use allocx_bench::{BenchConfig, Output, Stage, pin_current_worker};
use std::{
    env,
    io::{Error, Result},
};

#[cfg(all(feature = "simd", target_arch = "x86_64"))]
use {
    allocx_simd::{Backend, Block16},
    std::is_x86_feature_detected,
};

fn backend() -> Result<(&'static str, &'static str)> {
    if cfg!(any(
        all(feature = "simd", feature = "tpht-chained"),
        all(feature = "panic-api", feature = "diagnostics"),
        feature = "diagnostic-events",
        feature = "inspect-ext"
    )) {
        return Err(Error::other("unregistered mixed hash features"));
    }
    if cfg!(feature = "simd") {
        // Require the fixed matcher actually used by Hash, not the slice engine.
        #[cfg(all(feature = "simd", target_arch = "x86_64"))]
        if Block16::backend() == Backend::Sse2 && is_x86_feature_detected!("sse2") {
            return Ok(("simd", "swiss-sse2"));
        }
        return Err(Error::other(
            "SIMD requires a native x86_64 + SSE2 build and host",
        ));
    }
    if cfg!(feature = "tpht-chained") {
        Ok(("chained", "chained-full-key"))
    } else {
        Ok(("swiss", "swiss-scalar"))
    }
}

pub(crate) struct Runner;

impl Runner {
    pub(crate) fn run(
        target: &str,
        suffix: &str,
        dispatch: fn(&BenchConfig, &mut Output, usize, u64) -> Result<()>,
    ) -> Result<()> {
        let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
            println!(
                "Run python3 scripts/bench.py run -p allocx-hash --bench {target} --variant <variant> --out <new-directory>"
            );
            return Ok(());
        };
        let (variant, cap) = backend()?;
        let args = config.inputs();
        if args.stage == Stage::Identity {
            println!("1,allocx-hash,{target},{variant}{suffix},{cap}");
            return Ok(());
        }
        if args.threads != 1 || args.cpus.len() != 1 || !args.params.is_empty() {
            return Err(Error::other(
                "hash is a single-worker suite with no custom parameters",
            ));
        }
        if args.size == "full" {
            return Err(Error::other(
                "no revised full hash gate; use small or explicit sizing",
            ));
        }
        let n = args
            .items
            .unwrap_or(if args.size == "smoke" { 1024 } else { 16384 });
        if !(2..=usize::MAX / 1000).contains(&n)
            || args.memory_bytes.is_some_and(|v| n as u64 > v / 256)
        {
            return Err(Error::other(
                "insufficient size or memory budget for hash workset",
            ));
        }
        pin_current_worker(args.cpus[0])?;
        let mut out = Output::open(&config)?;
        for &seed in &args.seeds {
            dispatch(&config, &mut out, n, seed)?;
        }
        out.finish()
    }
}
