//! Common deterministic u32 input. The 32-byte edits expand every word into a
//! complete [u32; 8]. Full-state verification is separate from short sample tags.

mod growth;

use growth::Build;
use std::{
    env,
    io::{Error, Result},
};

use allocx_bench::{BenchConfig, Output, Stage, pin_current_worker};
use allocx_core::{AllocRequest, Release, ResizeRange};

pub(super) struct Run<'a> {
    config: &'a BenchConfig,
    seed: u64,
    data: &'a [u32],
    native: bool,
}

impl Run<'_> {
    pub(super) fn config(&self) -> &BenchConfig {
        self.config
    }

    pub(super) fn data(&self) -> &[u32] {
        self.data
    }

    pub(super) fn seed(&self) -> u64 {
        self.seed
    }

    pub(super) fn trace(&self, id: &str) -> u64 {
        self.data
            .iter()
            .copied()
            .chain(id.bytes().map(u32::from))
            .fold(self.seed, |h, x| {
                h.rotate_left(17).wrapping_mul(0x9e3779b185ebca87) ^ u64::from(x)
            })
    }

    pub(super) fn stage(&self) -> Stage {
        self.config.inputs().stage
    }

    pub(super) fn is_prefix(old: AllocRequest, new: AllocRequest, ranges: &[ResizeRange]) -> bool {
        old.layout().align() == new.layout().align()
            && ranges
                .iter()
                .all(|r| r.len == 0 || (r.source_offset == 0 && r.destination_offset == 0))
    }

    pub(super) fn ensure(ok: bool, label: &str) -> Result<()> {
        if !ok {
            return Err(Error::other(label.to_owned()));
        }
        Ok(())
    }

    pub(super) fn tag(values: &[u32]) -> u64 {
        let n = values.len();
        (u64::from(values[0]) << 32 | u64::from(values[n - 1]))
            ^ u64::from(values[n / 2]).rotate_left(17)
            ^ n as u64
    }

    pub(super) fn execute<A: Default + Release>(
        target: &str,
        variant: &str,
        extra: impl Fn(&Run<'_>, &mut Output) -> Result<()>,
    ) -> Result<()> {
        let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
            println!(
                "Use python3 scripts/bench.py run -p allocx-vec --bench {target} --variant {variant} --out <new-directory>"
            );
            return Ok(());
        };
        let args = config.inputs();
        if args.stage == Stage::Identity {
            println!("1,allocx-vec,{target},{variant},none");
            return Ok(());
        }
        Self::ensure(
            args.threads == 1 && args.cpus.len() == 1 && args.part == "all",
            "expected one CPU and --part all",
        )?;
        let n = match (args.size.as_str(), args.items) {
            ("smoke", None) => 257,
            ("small", None) => 4096,
            ("custom", Some(n @ 64..=65536)) => n,
            _ => {
                return Err(Error::other(
                    "use smoke, small, or --items 64..65536; no full sizing rule",
                ));
            }
        };
        pin_current_worker(args.cpus[0])?;
        let mut output = Output::open(&config)?;
        for &seed in &args.seeds {
            let mut state = seed;
            let data: Vec<_> = (0..n)
                .map(|_| {
                    state = state
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    (state >> 32) as u32
                })
                .collect();
            let run = Run {
                config: &config,
                seed,
                data: &data,
                native: variant == "realloc",
            };
            Build::run::<A>(&run, &mut output)?;
            extra(&run, &mut output)?;
        }
        output.finish()
    }
}
