//! Shared input, allocator and reporting for the three stats targets.
use std::{
    alloc::Layout,
    env,
    io::{Error, Result as IoResult},
    process::ExitCode,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

use allocx_bench::{
    BenchConfig, HostSystem, Observation, Output, Stage, Workload, pin_current_worker,
};
use allocx_core::{
    AllocError, AllocGoal, AllocRequest, Allocate, Inspect, InspectNodeIndex, InspectOutput,
    LiveBlock, MemoryStats, Release,
};

const BYTES: usize = 64;

type Suite = fn(&BenchConfig, &mut Output, usize, u64) -> IoResult<()>;

pub struct Protocol;

impl Protocol {
    pub const fn bytes() -> usize {
        BYTES
    }

    pub fn require(valid: bool, reason: &'static str) -> IoResult<()> {
        if valid {
            Ok(())
        } else {
            Err(Error::other(reason))
        }
    }

    pub fn digest(input: impl IntoIterator<Item = u64>) -> u64 {
        input.into_iter().fold(0xcbf2_9ce4_8422_2325, |a, b| {
            (a ^ b).wrapping_mul(0x100_0000_01b3)
        })
    }

    pub fn request() -> AllocRequest {
        let layout = Layout::from_size_align(BYTES, 16).expect("fixed 64/16 layout");
        AllocRequest::try_new(layout).expect("nonzero")
    }

    pub fn emit(
        out: &mut Output,
        work: &Workload<'_>,
        implementation: &str,
        (key, unit): (&str, &str),
        value: Option<usize>,
    ) -> IoResult<()> {
        out.observation(
            work,
            implementation,
            Observation {
                stage: "audit",
                key,
                index: 0,
                value: value.map(|v| v as u128),
                unit,
                quality: "exact",
                reason: if value.is_some() {
                    ""
                } else {
                    "not collected by this policy"
                },
            },
        )
    }

    fn run(target: &str, variant: &str, parallel: bool, suite: Suite) -> IoResult<()> {
        let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
            println!(
                "Run scripts/bench.py run -p allocx-stats --variant {variant} --out <fresh-path>"
            );
            return Ok(());
        };
        let args = config.inputs();
        if args.stage == Stage::Identity {
            let capability = if cfg!(feature = "inspect-ext") {
                "atomic.inspect-ext"
            } else {
                "atomic"
            };
            println!("1,allocx-stats,{target},{variant},{capability}");
            return Ok(());
        }
        Self::require(
            args.part == "all"
                && args.threads == args.cpus.len()
                && (parallel || args.threads == 1),
            "expected all and one CPU per worker",
        )?;
        if !parallel {
            pin_current_worker(args.cpus[0])?;
        }
        Self::require(
            args.memory_bytes
                .is_none_or(|bytes| bytes >= (4 + 2 * args.threads as u64) << 20),
            "insufficient memory for the runner and worker stacks",
        )?;
        let items = match (args.size.as_str(), args.items) {
            ("smoke", None) => 128,
            ("small", None) => 8192,
            ("custom", Some(n @ 1..=65536)) => n,
            _ => return Err(Error::other("expected smoke/small or --items 1..=65536")),
        };
        let mut out = Output::open(&config)?;
        for &seed in &args.seeds {
            suite(&config, &mut out, items, seed)?;
        }
        out.finish()
    }

    pub fn launch(target: &str, variant: &str, parallel: bool, suite: Suite) -> ExitCode {
        match Self::run(target, variant, parallel, suite) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{target}: {error}");
                ExitCode::FAILURE
            }
        }
    }
}

// AUDIT is true only for the unclocked independent accounting pass. The
// explicit host adapter does not report stats of its own, even in that pass.
#[derive(Default)]
pub struct Host<const AUDIT: bool, const INJECT: bool = false> {
    allocations: AtomicUsize,
    releases: AtomicUsize,
}

impl<const AUDIT: bool, const INJECT: bool> Host<AUDIT, INJECT> {
    pub fn check(&self, count: usize) -> IoResult<Option<usize>> {
        if !AUDIT {
            return Ok(None);
        }
        let allocated = self.allocations.load(Relaxed);
        Protocol::require(
            allocated == count && self.releases.load(Relaxed) == count,
            "upstream allocation/release imbalance",
        )?;
        Ok(Some(allocated))
    }
}

// SAFETY: The successful allocation is forwarded unchanged. Auditing cannot fail.
unsafe impl<const AUDIT: bool, const INJECT: bool> Allocate for Host<AUDIT, INJECT> {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        // Only Inspect setup uses this explicit failure fixture. The outer
        // request fails once but records both distinct error categories.
        if INJECT && goal.request().layout().size() == 1 {
            return Err(AllocError::quota_exceeded().with_prior(AllocError::exhausted()));
        }
        let ptr = HostSystem.try_allocate(goal)?;
        if AUDIT {
            self.allocations.fetch_add(1, Relaxed);
        }
        Ok(ptr)
    }
}

// SAFETY: A successful request is released exactly once in the original System domain.
unsafe impl<const AUDIT: bool, const INJECT: bool> Release for Host<AUDIT, INJECT> {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: Caller supplies the unique live owner and its exact request.
        unsafe { HostSystem.release(current) };
        if AUDIT {
            self.releases.fetch_add(1, Relaxed);
        }
    }
}

impl<const AUDIT: bool, const INJECT: bool> Inspect for Host<AUDIT, INJECT> {
    fn inspect(&self, out: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        out.push_node("bench::System", None, parent, MemoryStats::default());
    }
}
