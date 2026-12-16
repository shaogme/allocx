//! Hash benchmark entry. Build pure, panic-adapter and instrumented matrices separately.
//! Only the diagnostic build routes the hosted allocator through allocation counters.
#[cfg(not(feature = "panic-api"))]
#[path = "suite/adapters.rs"]
mod adapters;
#[cfg(not(any(feature = "diagnostics", feature = "panic-api")))]
#[path = "suite/api.rs"]
mod api;
#[cfg(feature = "panic-api")]
#[path = "suite/collect.rs"]
mod collect;
#[cfg(all(feature = "diagnostics", not(feature = "panic-api")))]
#[path = "suite/failure.rs"]
mod failure;
#[cfg(not(any(feature = "diagnostics", feature = "panic-api")))]
#[path = "suite/layout.rs"]
mod layout;
#[cfg(all(feature = "diagnostics", not(feature = "panic-api")))]
#[path = "suite/measurements.rs"]
mod measurements;
#[cfg(all(feature = "diagnostics", not(feature = "panic-api")))]
#[path = "suite/profile.rs"]
mod profile;
#[path = "suite/runner.rs"]
mod runner;
#[cfg(any(not(feature = "diagnostics"), feature = "panic-api"))]
#[path = "suite/timing.rs"]
mod timing;
#[path = "suite/traces.rs"]
mod traces;

use allocx_bench::{BenchConfig, Output};
use std::io::{Error, Result};

fn main() -> Result<()> {
    let suffix = if cfg!(feature = "panic-api") {
        "-collect"
    } else if cfg!(feature = "diagnostics") {
        "-audit"
    } else {
        ""
    };
    runner::Runner::run("hash_ops", suffix, dispatch)
}

fn dispatch(config: &BenchConfig, out: &mut Output, n: usize, seed: u64) -> Result<()> {
    let part = config.inputs().part.as_str();
    #[cfg(any(not(feature = "diagnostics"), feature = "panic-api"))]
    let clock = &mut timing::Clock::new(config, out);
    #[cfg(not(any(feature = "diagnostics", feature = "panic-api")))]
    let extra = n.clamp(128, 4096);
    match part {
        #[cfg(not(any(feature = "diagnostics", feature = "panic-api")))]
        "core" => {
            for scale in [750, 875, 950] {
                let tr = traces::Generator::make(n * scale / 1000, seed);
                clock.core(&tr, scale);
            }
        }
        #[cfg(not(any(feature = "diagnostics", feature = "panic-api")))]
        "api" => api::Api::run(clock, &traces::Generator::make(extra, seed)),
        #[cfg(not(any(feature = "diagnostics", feature = "panic-api")))]
        "layout" => layout::LayoutMatrix::run(clock, &traces::Generator::make(extra, seed)),
        #[cfg(feature = "panic-api")]
        "collect" => collect::Collect::run(clock, n.clamp(128, 4096), seed),
        #[cfg(all(feature = "diagnostics", not(feature = "panic-api")))]
        "audit" => {
            for scale in [750, 875, 950] {
                let tr = traces::Generator::make(n * scale / 1000, seed);
                profile::Profile::run(config, out, &tr, scale);
            }
            failure::Failures::run(config, out, seed);
        }
        _ => {
            return Err(Error::other(
                "part is not supported in this feature configuration",
            ));
        }
    }
    Ok(())
}
