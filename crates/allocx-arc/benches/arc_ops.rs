//! Pointer-atomic Arc throughput: see benches/README.md for pinning and denominators.

#[cfg(target_has_atomic = "ptr")]
mod ownership;

#[cfg(target_has_atomic = "ptr")]
mod single;

#[cfg(target_has_atomic = "ptr")]
mod workers;

#[cfg(target_has_atomic = "ptr")]
use self::{single::Single, workers::Workers};

#[cfg(target_has_atomic = "ptr")]
use std::{
    alloc::System,
    env,
    io::{Error, Result},
    process::ExitCode,
    time::Duration,
};

#[cfg(target_has_atomic = "ptr")]
use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload, pin_current_worker};

#[cfg(target_has_atomic = "ptr")]
#[global_allocator]
static SYSTEM: System = System;

#[cfg(target_has_atomic = "ptr")]
pub fn require(ok: bool, reason: &'static str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(Error::other(reason))
    }
}

#[cfg(target_has_atomic = "ptr")]
pub struct Input<'a> {
    config: &'a BenchConfig,
    seed: u64,
    items: usize,
}

#[cfg(target_has_atomic = "ptr")]
impl<'a> Input<'a> {
    pub fn config(&self) -> &BenchConfig {
        self.config
    }

    pub fn items(&self) -> usize {
        self.items
    }

    pub fn word(&self, index: usize) -> u64 {
        self.seed
            .wrapping_add((index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
            .rotate_left(11)
    }

    pub fn case(
        &self,
        id: &'static str,
        unit: &'static str,
        setup: &'static str,
        digest: u64,
    ) -> Workload<'static> {
        let units = self.items as u64 * self.config.inputs().threads as u64;
        let trace = id
            .bytes()
            .map(u64::from)
            .chain([self.seed, self.items as u64, units])
            .fold(0xcbf2_9ce4_8422_2325, |h, x| {
                (h ^ x).wrapping_mul(0x100_0000_01b3)
            });
        Workload {
            id,
            lane: Stage::Timing,
            seed: self.seed,
            items: self.items as u64,
            unit,
            setup,
            allocator: "HostSystem",
            trace_digest: trace,
            expected: Datum {
                units_per_iter: units,
                digest,
            },
            comparison: Comparison::Paired("std-Arc-System"),
        }
    }

    pub fn measure(
        &self,
        output: &mut Output,
        case: &Workload<'_>,
        mut reference: impl FnMut(usize) -> Result<(Datum, Duration)>,
        mut candidate: impl FnMut(usize) -> Result<(Datum, Duration)>,
    ) -> Result<()> {
        match self.config.inputs().stage {
            Stage::Plan => output.plan(self.config, case),
            Stage::Verify => {
                let control = reference(1)?.0;
                require(
                    control.digest == case.expected.digest
                        && control.units_per_iter == case.expected.units_per_iter,
                    "bad std Arc result",
                )?;
                output.check(case, candidate(1)?.0)
            }
            Stage::Timing => output.execute_timed(self.config, case, reference, candidate),
            _ => Err(Error::other("expected Arc timing")),
        }
    }
}

#[cfg(target_has_atomic = "ptr")]
fn run() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!(
            "Use scripts/bench.py run -p allocx-arc --bench arc_ops --variant fallible --part single --out <fresh-path>"
        );
        return Ok(());
    };
    let args = config.inputs();
    if args.stage == Stage::Identity {
        let variant = if cfg!(feature = "panic-api") {
            "panic-api"
        } else {
            "fallible"
        };
        println!("1,allocx-arc,arc_ops,{variant},ptr-atomic");
        return Ok(());
    }
    require(args.threads == args.cpus.len(), "need one CPU per worker")?;
    let parallel = match args.part.as_str() {
        "single" if args.threads == 1 => {
            pin_current_worker(args.cpus[0])?;
            false
        }
        "workers" if (2..=256).contains(&args.threads) => true,
        _ => {
            return Err(Error::other(
                "single requires 1 CPU; workers requires 2..=256 CPUs",
            ));
        }
    };
    let items = match (args.size.as_str(), args.items) {
        ("smoke", None) => {
            if parallel {
                2048
            } else {
                128
            }
        }
        ("small", None) => {
            if parallel {
                65536
            } else {
                4096
            }
        }
        ("custom", Some(n @ 1..=65536)) => n,
        _ => return Err(Error::other("unsupported size or items outside 1..=65536")),
    };
    let estimate = (4 << 20)
        + if parallel {
            args.threads as u64 * (3 << 20)
        } else {
            items as u64 * 512
        };
    require(
        args.memory_bytes.is_none_or(|limit| limit >= estimate),
        "insufficient Arc fixture memory",
    )?;
    let mut output = Output::open(&config)?;
    for &seed in &args.seeds {
        let input = Input {
            config: &config,
            seed,
            items,
        };
        if parallel {
            Workers::run(&input, &mut output)?;
        } else {
            Single::run(&input, &mut output)?;
        }
    }
    output.finish()
}

#[cfg(target_has_atomic = "ptr")]
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_has_atomic = "ptr"))]
fn main() {
    panic!("allocx-arc requires target_has_atomic = ptr");
}
