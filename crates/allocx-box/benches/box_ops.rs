//! Sized Box only. Run via scripts/bench.py; smoke=64, small=4096,
//! --items 1..=65536. One item is one owner, including for ZSTs.
//! Both successful paths use System. Stable std has no matching recoverable
//! constructor, so only the candidate runs the refusal and allocator audits.

mod audit;

use std::{
    alloc::System,
    boxed::Box as StdBox,
    env,
    hint::black_box,
    io::{Error, Result},
    ops::Deref,
    process::ExitCode,
    ptr::from_ref,
    time::{Duration, Instant},
};

use allocx_bench::{
    BenchConfig, Comparison, Datum, HostSystem, Output, Stage, Workload, pin_current_worker,
};
use allocx_box::Box as AxBox;

use audit::Audit;

#[global_allocator]
static SYSTEM: System = System;

/// Reject an invalid trajectory or fixture.
pub fn require(valid: bool, message: &'static str) -> Result<()> {
    if valid {
        Ok(())
    } else {
        Err(Error::other(message))
    }
}

/// Order-sensitive checksum for one trace.
pub fn digest(words: impl IntoIterator<Item = u64>) -> u64 {
    words.into_iter().fold(0xcbf2_9ce4_8422_2325, |h, x| {
        (h ^ x).wrapping_mul(0x100_0000_01b3)
    })
}

/// Sized value with a deterministic payload projection.
pub trait Payload: Copy {
    /// Stable case ID suffix.
    const NAME: &'static str;

    /// Build one payload before the clock.
    fn from_word(x: u64) -> Self;

    /// Read back its payload or zero for a ZST.
    fn word(&self) -> u64;
}

impl Payload for u64 {
    const NAME: &'static str = "u64";

    fn from_word(x: u64) -> Self {
        x
    }

    fn word(&self) -> u64 {
        *self
    }
}

#[repr(align(64))]
#[derive(Clone, Copy)]
struct Aligned(u64);

impl Payload for Aligned {
    const NAME: &'static str = "aligned64";

    fn from_word(x: u64) -> Self {
        Self(x)
    }

    fn word(&self) -> u64 {
        self.0
    }
}

impl Payload for () {
    const NAME: &'static str = "zst";

    fn from_word(_: u64) -> Self {}

    fn word(&self) -> u64 {
        0
    }
}

trait Owner<T>: Deref<Target = T> + Sized {
    fn new_owner(value: T) -> Self;

    fn recover(self) -> T;
}

impl<T> Owner<T> for StdBox<T> {
    fn new_owner(value: T) -> Self {
        StdBox::new(value)
    }

    fn recover(self) -> T {
        *self
    }
}

impl<T> Owner<T> for AxBox<T, HostSystem> {
    fn new_owner(value: T) -> Self {
        Self::try_new_in(value, HostSystem)
            .unwrap_or_else(|_| panic!("unexpected Box allocation failure"))
    }

    fn recover(self) -> T {
        self.into_inner()
    }
}

/// Original deterministic words for one seed.
pub struct Input {
    seed: u64,
    words: Vec<u64>,
}

impl Input {
    fn new(seed: u64, n: usize) -> Self {
        let words = (0..n as u64)
            .map(|i| {
                seed.wrapping_add(i.wrapping_mul(0x9e37_79b9_7f4a_7c15))
                    .rotate_left(17)
            })
            .collect();
        Self { seed, words }
    }

    fn work<'a>(&self, id: &'a str, lane: Stage, setup: &'a str, expected: u64) -> Workload<'a> {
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

    fn expected<T: Payload>(&self) -> u64 {
        // Compute the oracle from the original integers, not a Box round trip.
        if size_of::<T>() == 0 {
            digest(self.words.iter().map(|_| 0))
        } else {
            digest(self.words.iter().copied())
        }
    }
}

#[derive(Clone, Copy)]
enum Op {
    New,
    Take,
    Drop,
    Pair,
}

impl Op {
    fn sample<T: Payload, B: Owner<T>>(
        self,
        values: &[T],
        reps: usize,
    ) -> Result<(Datum, Duration)> {
        let n = values.len();
        let mut owners = Vec::<B>::with_capacity(n);
        let mut recovered = Vec::<T>::with_capacity(n);
        let mut elapsed = Duration::ZERO;
        let mut result = None;
        for _ in 0..reps {
            owners.clear();
            recovered.clear();
            if matches!(self, Self::Drop | Self::Take) {
                owners.extend(values.iter().copied().map(B::new_owner));
                black_box(&owners);
                require(
                    owners.iter().all(|b| from_ref(&**b).is_aligned()),
                    "misaligned input owner",
                )?;
            }
            if matches!(self, Self::Drop) {
                result = Some(digest(owners.iter().map(|b| b.word())));
            }
            let start = Instant::now();
            match self {
                Self::New => {
                    for &value in black_box(values) {
                        owners.push(black_box(B::new_owner(value)));
                    }
                }
                Self::Take => {
                    for owner in owners.drain(..) {
                        recovered.push(black_box(owner).recover());
                    }
                }
                Self::Drop => {
                    for owner in owners.drain(..) {
                        drop(black_box(owner));
                    }
                }
                Self::Pair => {
                    for &value in black_box(values) {
                        let owner = black_box(B::new_owner(value));
                        recovered.push(*owner);
                        drop(owner);
                    }
                }
            }
            black_box((&owners, &recovered));
            elapsed += start.elapsed();
            match self {
                Self::New => {
                    require(
                        owners.len() == n && owners.iter().all(|b| from_ref(&**b).is_aligned()),
                        "bad live owners",
                    )?;
                    result = Some(digest(owners.iter().map(|b| b.word())));
                }
                Self::Take | Self::Pair => {
                    require(
                        owners.is_empty() && recovered.len() == n,
                        "incomplete recovery",
                    )?;
                    result = Some(digest(recovered.iter().map(T::word)));
                }
                Self::Drop => require(owners.is_empty(), "owners not dropped")?,
            }
        }
        Ok((
            Datum {
                units_per_iter: n as u64,
                digest: result.ok_or_else(|| Error::other("empty Box sample"))?,
            },
            elapsed,
        ))
    }
}

fn layout<T: Payload>(config: &BenchConfig, output: &mut Output, input: &Input) -> Result<()> {
    let values: Vec<_> = input.words.iter().copied().map(T::from_word).collect();
    let expected = input.expected::<T>();
    for op in [Op::New, Op::Take, Op::Drop, Op::Pair] {
        let (name, setup) = match op {
            Op::New => (
                "new",
                "box prepared values into reserved slots; cleanup outside clock",
            ),
            Op::Take => (
                "into-inner",
                "prebuilt owners; extract and release into reserved slots",
            ),
            Op::Drop => ("drop", "prebuilt owners; destroy and release only"),
            Op::Pair => (
                "construct-drop",
                "box, copy out to reserved slots and immediately drop each owner",
            ),
        };
        let id = format!("box.{name}.{}", T::NAME);
        let mut spec = input.work(&id, Stage::Timing, setup, expected);
        spec.comparison = Comparison::Paired("std-Box-System");
        if matches!(op, Op::Pair) {
            spec.unit = "pair";
        }
        let reference = |r| op.sample::<T, StdBox<T>>(&values, r);
        let candidate = |r| op.sample::<T, AxBox<T, HostSystem>>(&values, r);
        match config.inputs().stage {
            Stage::Plan => output.plan(config, &spec)?,
            Stage::Verify => {
                let control = reference(1)?.0;
                require(
                    control.digest == expected && control.units_per_iter == spec.items,
                    "std Box mismatch",
                )?;
                output.check(&spec, candidate(1)?.0)?;
            }
            Stage::Timing => output.execute_timed(config, &spec, reference, candidate)?,
            _ => {}
        }
    }
    Audit::space(config, output, input, &values)
}

fn run() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("Run python3 scripts/bench.py run -p allocx-box --size smoke --out <fresh-path>");
        return Ok(());
    };
    let args = config.inputs();
    if args.stage == Stage::Identity {
        println!("1,allocx-box,box_ops,fallible,none");
        return Ok(());
    }
    require(
        args.part == "all" && args.threads == 1 && args.cpus.len() == 1,
        "expected all and one CPU",
    )?;
    let n = match (args.size.as_str(), args.items) {
        ("smoke", None) => 64,
        ("small", None) => 4096,
        ("custom", Some(n @ 1..=65536)) => n,
        _ => return Err(Error::other("unsupported size or items outside 1..=65536")),
    };
    require(
        args.memory_bytes
            .is_none_or(|limit| limit >= (4 << 20) + n as u64 * 1024),
        "insufficient memory for Box fixtures",
    )?;
    pin_current_worker(args.cpus[0])?;
    let mut output = Output::open(&config)?;
    for &seed in &args.seeds {
        let input = Input::new(seed, n);
        layout::<u64>(&config, &mut output, &input)?;
        layout::<Aligned>(&config, &mut output, &input)?;
        layout::<()>(&config, &mut output, &input)?;
        Audit::failure(&config, &mut output, &input)?;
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
