//! Single-threaded Rc benchmarks. See benches/README.md for the timing and
//! allocation boundaries; run through scripts/bench.py, not cargo bench.

#[cfg(not(feature = "panic-api"))]
mod audit;
mod timing;

use std::{
    alloc::System,
    convert::Infallible,
    env,
    io::{Error, Result as IoResult},
    process::ExitCode,
};

use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload, pin_current_worker};
use allocx_core::TryClone;

#[global_allocator]
static SYSTEM: System = System;

/// Identical payload and copy policy on both successful paths.
#[derive(Clone, Copy, Debug)]
pub struct Word(u64);

impl Word {
    /// Wrap a generated word without allocating.
    pub fn new(value: u64) -> Self {
        Self(value)
    }

    /// Read the payload independently of the ownership policy.
    pub fn value(&self) -> u64 {
        self.0
    }

    /// The same write for all three mutation topologies, including u64::MAX.
    pub fn increment(&mut self) {
        self.0 = self.0.wrapping_add(1);
    }
}

impl TryClone for Word {
    type Error = Infallible;

    fn try_clone(&self) -> Result<Self, Self::Error> {
        Ok(*self)
    }
}

/// Reject an unexpected transition even in optimized builds.
pub fn require(valid: bool, reason: &'static str) -> IoResult<()> {
    if valid {
        Ok(())
    } else {
        Err(Error::other(reason))
    }
}

/// One ordered trace, independent of batch calibration and pointer addresses.
pub fn digest(values: impl IntoIterator<Item = u64>) -> u64 {
    values.into_iter().fold(0xcbf2_9ce4_8422_2325, |h, word| {
        (h ^ word).wrapping_mul(0x100_0000_01b3)
    })
}

/// Unmodified seed words, used as an independent oracle.
pub struct Input {
    seed: u64,
    words: Vec<u64>,
}

impl Input {
    fn new(seed: u64, n: usize) -> Self {
        let words = (0..n as u64)
            .map(|i| {
                seed.wrapping_add(i.wrapping_mul(0x9e37_79b9_7f4a_7c15))
                    .rotate_left(19)
            })
            .collect();
        Self { seed, words }
    }

    /// Borrow one original trace, shared by both arms.
    pub fn words(&self) -> &[u64] {
        &self.words
    }

    /// Describe one pass over the input; instrumentation is opt-in.
    pub fn spec<'a>(
        &self,
        id: &'a str,
        lane: Stage,
        setup: &'a str,
        expected: u64,
    ) -> Workload<'a> {
        Workload {
            id,
            lane,
            seed: self.seed,
            items: self.words.len() as u64,
            unit: "owner",
            setup,
            allocator: "HostSystem",
            trace_digest: digest(id.bytes().map(u64::from).chain(self.words.iter().copied())),
            expected: Datum {
                units_per_iter: self.words.len() as u64,
                digest: expected,
            },
            comparison: Comparison::Absolute,
        }
    }
}

fn run() -> IoResult<()> {
    let variant = if cfg!(feature = "panic-api") {
        "panic-api"
    } else {
        "fallible"
    };
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!(
            "Run scripts/bench.py run -p allocx-rc --variant {variant} --size smoke --out <fresh-path>"
        );
        return Ok(());
    };
    let args = config.inputs();
    if args.stage == Stage::Identity {
        println!("1,allocx-rc,rc_ops,{variant},none");
        return Ok(());
    }
    require(
        args.part == "all" && args.threads == 1 && args.cpus.len() == 1 && args.params.is_empty(),
        "expected part all, one CPU, no extra parameters",
    )?;
    let n = match (args.size.as_str(), args.items) {
        ("smoke", None) => 64,
        ("small", None) => 4096,
        ("custom", Some(n @ 1..=65536)) => n,
        _ => return Err(Error::other("unsupported size or items outside 1..=65536")),
    };
    require(
        args.memory_bytes
            .is_none_or(|limit| limit >= (4 << 20) + n as u64 * 2048),
        "insufficient memory for Rc fixtures",
    )?;
    pin_current_worker(args.cpus[0])?;
    let mut output = Output::open(&config)?;
    for &seed in &args.seeds {
        let input = Input::new(seed, n);
        timing::Op::run(&config, &mut output, &input)?;
        #[cfg(not(feature = "panic-api"))]
        audit::Audit::run(&config, &mut output, &input)?;
    }
    output.finish()
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
