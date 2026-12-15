//! Hosted hash measurement driver. Invoke through scripts/bench-hash.py.
#![deny(unsafe_op_in_unsafe_fn)]

#[path = "hash_collections/adapters.rs"]
mod adapters;
#[cfg(not(feature = "hash-diagnostics"))]
#[path = "hash_collections/api.rs"]
mod api;
#[cfg(all(feature = "panic-api", not(feature = "hash-diagnostics")))]
#[path = "hash_collections/collect.rs"]
mod collect;
#[cfg(all(feature = "hash-diagnostics", feature = "quota"))]
#[path = "hash_collections/failure.rs"]
mod failure;
#[cfg(not(feature = "hash-diagnostics"))]
#[path = "hash_collections/layout.rs"]
mod layout;
#[cfg(feature = "hash-diagnostics")]
#[path = "hash_collections/profile.rs"]
mod profile;
#[cfg(not(feature = "hash-diagnostics"))]
#[path = "hash_collections/tail.rs"]
mod tail;
#[cfg(not(feature = "hash-diagnostics"))]
#[path = "hash_collections/timing.rs"]
mod timing;
#[path = "hash_collections/traces.rs"]
mod traces;

use std::env;
use traces::Generator;

#[cfg(feature = "hash-diagnostics")]
use {
    adapters::{LocalMap, LocalSet, Table},
    profile::Profile,
};

#[cfg(not(feature = "hash-diagnostics"))]
use {api::Api, layout::LayoutMatrix, tail::Tail, timing::Clock};

#[cfg(all(feature = "hash-diagnostics", feature = "quota"))]
use failure::Failure;

#[cfg(all(feature = "panic-api", not(feature = "hash-diagnostics")))]
use collect::Collect;

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.is_empty() || args == ["--help"] || args == ["--bench"] {
        println!(
            "Use python3 scripts/bench-hash.py --help. Driver: stage N seeds part min_ns cycles"
        );
        return;
    }
    let stage = &args[0];
    let backend = if cfg!(feature = "hash-tpht") {
        "chained"
    } else if cfg!(feature = "hash-simd")
        && cfg!(all(
            target_arch = "x86_64",
            target_feature = "sse2",
            not(miri)
        ))
    {
        "swiss-simd"
    } else {
        "swiss"
    };
    if stage == "identity" {
        println!(
            "backend={backend} diagnostics={} quota={} panic_api={} simd={}",
            cfg!(feature = "hash-diagnostics"),
            cfg!(feature = "quota"),
            cfg!(feature = "panic-api"),
            cfg!(feature = "hash-simd")
        );
        return;
    }
    if cfg!(feature = "panic-api") != (args.get(3).is_some_and(|s| s == "collect")) {
        panic!("panic-api is not the fallible comparison");
    }
    if cfg!(all(feature = "hash-tpht", feature = "hash-simd")) {
        panic!("build each backend separately");
    }
    #[cfg(all(feature = "hash-diagnostics", feature = "quota"))]
    if stage == "failure" {
        Failure::run();
        return;
    }
    assert_eq!(args.len(), 6);
    let base: usize = args[1].parse().expect("reference scale");
    assert!(base.is_power_of_two() && (32..=1 << 28).contains(&base));
    let seeds: Vec<u64> = args[2]
        .split(',')
        .map(|s| s.parse().expect("seed"))
        .collect();

    #[cfg(feature = "hash-diagnostics")]
    {
        assert!(matches!(stage.as_str(), "space" | "sizing" | "structure"));
        Profile::header(stage == "structure");
        for scale in [750, 875, 950] {
            for &seed in &seeds {
                let tr = Generator::make((base as u64 * scale as u64 / 1000) as usize, seed);
                if stage == "structure" {
                    Profile::structure(&tr);
                } else {
                    if stage == "space" {
                        for &c in Generator::cases(scale) {
                            LocalMap::verify(&tr, c);
                            LocalSet::verify(&tr, c);
                        }
                    }
                    Profile::space(&tr, scale, stage == "sizing");
                }
            }
        }
    }
    #[cfg(not(feature = "hash-diagnostics"))]
    {
        assert!(matches!(stage.as_str(), "verify" | "timing" | "tail"));
        let part = args[3].as_str();
        let clock = Clock::new(
            args[4].parse().expect("sample floor"),
            args[5].parse().expect("cycles"),
        );
        let tail = (stage == "tail").then(|| Tail::new(part));
        if tail.is_some() {
            Tail::header();
        } else {
            assert_eq!(stage == "verify", clock.verifying());
            clock.header();
        }
        for &seed in &seeds {
            if matches!(part, "core" | "all") || stage == "tail" {
                for scale in [750, 875, 950] {
                    let tr = Generator::make((base as u64 * scale as u64 / 1000) as usize, seed);
                    if let Some(measurements) = &tail {
                        measurements.run(&tr, scale);
                    } else {
                        clock.core(&tr, scale);
                    }
                }
            }
            if stage == "tail" {
                continue;
            }
            let n = base.clamp(128, 4096);
            #[cfg(feature = "panic-api")]
            if part == "collect" {
                Collect::run(&clock, n, seed);
            }
            if matches!(part, "api" | "all") {
                Api::run(&clock, &Generator::make(n, seed));
            }
            if matches!(part, "layout" | "all") {
                LayoutMatrix::run(&clock, &Generator::make(n, seed));
            }
        }
    }
}
