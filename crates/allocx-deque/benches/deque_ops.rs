//! Hosted u64 sequence trajectories. See docs/benchmarks/README.md for the controller.
//! --part all|ring|list; --size smoke = 64, small = 4096; --items 4..=65536
//! (list also accepts 1..=3). All setup, checking and final destruction are untimed.
//! Only the candidate uses explicit HostSystem, except the two arena transfers.
//! No allocator probes run in timing. Space rows are logical request bytes and
//! API calls at the collection boundary, not physical retention, RSS or syscalls.

#[path = "deque_ops/audit.rs"]
mod audit;
#[path = "deque_ops/list.rs"]
mod list;
#[path = "deque_ops/ring.rs"]
mod ring;

use std::{
    alloc::System,
    env,
    hint::black_box,
    io::{Error, Result},
    process::ExitCode,
    time::{Duration, Instant},
};

use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload, pin_current_worker};

// Match std's heap endpoint to HostSystem, without installing a counting wrapper.
#[global_allocator]
static SYSTEM: System = System;

/// Deterministic payloads shared by all trajectories for one seed.
pub struct Input {
    seed: u64,
    values: Vec<u64>,
    more: Vec<u64>,
}

impl Input {
    fn new(seed: u64, size: usize) -> Self {
        // SplitMix64. Distinct payloads also expose permutations and dropped nodes.
        let mut state = seed;
        let mut generate = || {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut x = state;
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            x ^ (x >> 31)
        };
        Self {
            seed,
            values: (0..size).map(|_| generate()).collect(),
            more: (0..size).map(|_| generate()).collect(),
        }
    }

    fn spec(
        &self,
        id: &'static str,
        setup: &'static str,
        unit: &'static str,
        expected: Datum,
    ) -> Workload<'static> {
        let trace_digest = digest(
            id.bytes()
                .map(u64::from)
                .chain(self.values.iter().chain(&self.more).copied()),
        );
        Workload {
            id,
            lane: Stage::Timing,
            seed: self.seed,
            items: self.values.len() as u64,
            unit,
            setup,
            allocator: "HostSystem",
            trace_digest,
            expected,
            comparison: Comparison::Absolute,
        }
    }
}

/// Order-sensitive checksum for one logical trace.
pub fn digest(values: impl IntoIterator<Item = u64>) -> u64 {
    values
        .into_iter()
        .fold(0xcbf2_9ce4_8422_2325, |hash, value| {
            (hash ^ value).wrapping_mul(0x100_0000_01b3)
        })
}

/// Units refer to a single complete iteration, not the measured batch.
pub fn datum(units: usize, digest: u64) -> Datum {
    Datum {
        units_per_iter: units as u64,
        digest,
    }
}

/// Fail fast on invalid setup or a breached output invariant.
pub fn require(valid: bool, reason: &'static str) -> Result<()> {
    if valid {
        Ok(())
    } else {
        Err(Error::other(reason))
    }
}

/// Keep the per-clock batch bounded even for destructive operations. Construct
/// each fixture before the clock, then validate the last result of this callback.
/// Verification uses exactly one fixture, under the same operation.
pub fn batches<T>(
    items: usize,
    repetitions: usize,
    prepare: impl Fn() -> T,
    operate: impl Fn(&mut T) -> Option<u64>,
    check: impl Fn(&T, Option<u64>) -> Result<Datum>,
) -> Result<(Datum, Duration)> {
    let width = (8192 / items).clamp(1, 128);
    let mut elapsed = Duration::ZERO;
    let mut result = None;
    let mut left = repetitions;
    while left != 0 {
        let n = left.min(width);
        let mut batch: Vec<_> = (0..n).map(|_| prepare()).collect();
        let mut last = None;
        let start = Instant::now();
        for target in black_box(&mut batch) {
            last = black_box(operate(black_box(target)));
        }
        black_box(&batch);
        elapsed += start.elapsed();
        if left == n {
            result = Some(check(&batch[n - 1], last)?);
        }
        left -= n;
    }
    Ok((
        result.ok_or_else(|| Error::other("empty trajectory"))?,
        elapsed,
    ))
}

fn run() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!(
            "Run python3 scripts/bench.py run -p allocx-deque --size smoke --out <fresh-path>"
        );
        return Ok(());
    };
    let args = config.inputs();
    if args.stage == Stage::Identity {
        let feature = if cfg!(feature = "panic-api") {
            "panic-api"
        } else {
            "none"
        };
        println!("1,allocx-deque,deque_ops,fallible,{feature}");
        return Ok(());
    }
    require(
        args.threads == 1 && args.cpus.len() == 1,
        "expected one CPU",
    )?;
    require(
        matches!(args.part.as_str(), "all" | "ring" | "list"),
        "unknown part",
    )?;
    let n = match (args.size.as_str(), args.items) {
        ("smoke", None) => 64,
        ("small", None) => 4096,
        ("custom", Some(n @ 1..=65536)) => n,
        _ => return Err(Error::other("unsupported size or items outside 1..=65536")),
    };
    require(args.part == "list" || n >= 4, "ring needs four slots")?;
    // Includes bounded trace snapshots and batches of simultaneous fixtures.
    require(
        args.memory_bytes
            .is_none_or(|limit| limit >= (4 << 20) + n as u64 * 2048),
        "insufficient memory for fixtures and traces",
    )?;
    pin_current_worker(args.cpus[0])?;
    let mut output = Output::open(&config)?;
    for &seed in &args.seeds {
        let input = Input::new(seed, n);
        if args.part != "list" {
            ring::Rings::run(&config, &mut output, &input)?;
        }
        if args.part != "ring" {
            list::Lists::run(&config, &mut output, &input)?;
        }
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
