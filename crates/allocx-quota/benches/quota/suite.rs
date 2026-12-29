mod boundary;
mod replay;

use std::{
    alloc::Layout,
    env,
    io::{Error, Result},
    time::Duration,
};

use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload, pin_current_worker};
use allocx_core::{AllocRequest, ResizeRange};
use allocx_quota::QuotaLimits;

use boundary::Evidence;
use replay::{Arm, Trial};

const LANES: usize = 16;

const PRESERVE: [ResizeRange; 1] = [ResizeRange {
    source_offset: 0,
    destination_offset: 0,
    len: 1,
}];

pub(super) struct Suite;

impl Suite {
    pub(super) const fn lanes() -> usize {
        LANES
    }

    pub(super) const fn preserve() -> [ResizeRange; 1] {
        PRESERVE
    }

    pub(super) fn request(bytes: usize) -> AllocRequest {
        let layout = Layout::from_size_align(bytes, 8).expect("bounded size");
        AllocRequest::try_new(layout).expect("nonzero")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Case {
    Global,
    Resize,
    Credit,
    Sweep,
    Rebuild,
}

#[derive(Clone, Copy)]
pub(super) struct Input {
    small: AllocRequest,
    large: AllocRequest,
}

pub(super) struct Trace<'a> {
    cpus: &'a [usize],
    operations: Vec<Input>,
    limits: QuotaLimits,
    pressure: AllocRequest,
    seed: u64,
    fingerprint: u64,
    bytes: u64,
}

impl Case {
    fn id(self) -> &'static str {
        match self {
            Self::Global => "quota.global.v1",
            Self::Resize => "quota.resize.v1",
            Self::Credit => "quota.credit.v1",
            Self::Sweep => "quota.sweep.v1",
            Self::Rebuild => "quota.rebuild.v1",
        }
    }

    fn setup(self) -> &'static str {
        match self {
            Self::Global => "global CAS: allocate/release, zero denials",
            Self::Resize => {
                "global CAS: allocate, grow +64, shrink back, release; copy one byte per resize"
            }
            Self::Credit => {
                "lane credit: allocate/release, zero denials; idle credits persist within batch"
            }
            Self::Sweep => {
                "lane credit: allocate, refuse full-cap request while live, release; 1 of 2 denied"
            }
            Self::Rebuild => {
                "shared ledger: hold transient+8 metadata, commit only metadata, release; no system allocation"
            }
        }
    }

    fn reference(self, workers: usize) -> Comparison {
        match self {
            Self::Credit | Self::Sweep => Comparison::Paired("ShardedQuota.global"),
            Self::Rebuild if workers == 1 => Comparison::Paired("Book.local"),
            Self::Rebuild => Comparison::Absolute,
            _ if workers == 1 => Comparison::Paired("Quota.cell"),
            _ => Comparison::Paired("SpinLock.Quota"),
        }
    }
}

impl<'a> Trace<'a> {
    fn new(cpus: &'a [usize], items: usize, seed: u64) -> Self {
        let workers = cpus.len();
        let limits = QuotaLimits::new(workers * 1024, workers * 16);
        let mut fingerprint = seed ^ workers as u64;
        let mut bytes = 0;
        let mut state = seed;
        let operations = (0..items)
            .map(|_| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                let size = 8 * (1 + (state >> 61) as usize);
                fingerprint = fingerprint.rotate_left(9).wrapping_add(size as u64);
                bytes += size as u64;
                Input {
                    small: Suite::request(size),
                    large: Suite::request(size + 64),
                }
            })
            .collect();
        Self {
            cpus,
            operations,
            limits,
            pressure: Suite::request(limits.max_live_bytes()),
            seed,
            fingerprint,
            bytes,
        }
    }

    fn expected(&self, case: Case) -> Datum {
        let n = self.operations.len() as u64;
        let workers = self.cpus.len() as u64;
        // All small requests are <= 64. The second attempt of a sweep
        // requests the entire budget while at least this worker is live.
        let dose = match case {
            Case::Global | Case::Credit => self.bytes,
            Case::Resize => 3 * self.bytes + 64 * n,
            Case::Sweep => self.bytes + self.limits.max_live_bytes() as u64 * n,
            Case::Rebuild => self.bytes + 8 * n,
        };
        Datum {
            units_per_iter: n * workers,
            digest: dose * workers,
        }
    }

    fn check(&self, case: Case, trial: &Trial) -> Result<Datum> {
        let actual = Datum {
            digest: trial.digest,
            units_per_iter: trial.rounds,
        };
        let expected = self.expected(case);
        if actual.digest != expected.digest || actual.units_per_iter != expected.units_per_iter {
            return Err(Error::other("wrong quota outcome or denominator"));
        }
        Ok(actual)
    }

    fn timed(&self, case: Case, arm: Arm, count: usize) -> Result<(Datum, Duration)> {
        let trial = arm.measure(self, case, count)?;
        Ok((self.check(case, &trial)?, trial.elapsed))
    }

    fn run_case(
        &self,
        config: &BenchConfig,
        out: &mut Output,
        case: Case,
        lane: Stage,
    ) -> Result<()> {
        let workers = self.cpus.len();
        let comparison = case.reference(workers);
        let setup = format!(
            "{}; workers={workers}; {} rounds/worker; fresh per batch; excludes spawn/pin/bind/reclaim",
            case.setup(),
            self.operations.len()
        );
        let allocator = if case == Case::Rebuild {
            format!(
                "16 slots; transient {} B; metadata {} B",
                workers * 64,
                workers * 8
            )
        } else {
            let policy = if matches!(case, Case::Credit | Case::Sweep) {
                "cached low 128/2 high 256/4 vs GLOBAL"
            } else {
                "GLOBAL vs logical quota"
            };
            format!(
                "System; {} B/{} blocks; 16 lanes; {policy}",
                self.limits.max_live_bytes(),
                self.limits.max_live_blocks()
            )
        };
        let work = Workload {
            id: case.id(),
            lane,
            seed: self.seed,
            items: self.operations.len() as u64,
            unit: "round",
            setup: &setup,
            allocator: &allocator,
            trace_digest: self.fingerprint ^ (case as u64).rotate_left(32),
            expected: self.expected(case),
            comparison,
        };
        match config.inputs().stage {
            Stage::Plan => out.plan(config, &work),
            Stage::Verify | Stage::Metrics
                if config.inputs().stage == Stage::Verify || lane == Stage::Metrics =>
            {
                let mut actual = None;
                for arm in [Arm::Reference, Arm::Candidate] {
                    if arm == Arm::Reference && matches!(comparison, Comparison::Absolute) {
                        continue;
                    }
                    let trial = arm.measure(self, case, 1)?;
                    actual = Some(self.check(case, &trial)?);
                    if config.inputs().stage == Stage::Metrics {
                        arm.observe(&work, out, trial)?;
                    }
                }
                if config.inputs().stage == Stage::Verify {
                    out.check(&work, actual.expect("candidate"))?;
                }
                Ok(())
            }
            Stage::Timing if lane == Stage::Timing => out.execute_timed(
                config,
                &work,
                |n| self.timed(case, Arm::Reference, n),
                |n| self.timed(case, Arm::Candidate, n),
            ),
            _ => Ok(()),
        }
    }
}

impl Suite {
    pub(super) fn run() -> Result<()> {
        let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
            println!(
                "Use scripts/bench.py run -p allocx-quota --bench quota_ops --variant native --part all --out <fresh-path>"
            );
            return Ok(());
        };
        let input = config.inputs();
        if input.stage == Stage::Identity {
            if cfg!(feature = "inspect-ext") {
                return Err(Error::other("unexpected inspect-ext in throughput profile"));
            }
            println!("1,allocx-quota,quota_ops,native,shared-sharded");
            return Ok(());
        }
        if input.part != "all"
            || input.cpus.len() != input.threads
            || !(1..=LANES).contains(&input.threads)
            || !input.params.is_empty()
        {
            return Err(Error::other(
                "quota requires part all and 1..=16 pinned workers",
            ));
        }
        let items = match (input.size.as_str(), input.items) {
            ("smoke", None) => 128,
            ("small", None) => 4096,
            ("custom", Some(n @ 1..=65536)) => n,
            _ => {
                return Err(Error::other(
                    "quota supports smoke, small or 1..=65536 rounds/worker",
                ));
            }
        };
        if input.threads == 1 {
            pin_current_worker(input.cpus[0])?;
        }
        let mut out = Output::open(&config)?;
        for &seed in &input.seeds {
            let trace = Trace::new(&input.cpus, items, seed);
            for case in [
                Case::Global,
                Case::Resize,
                Case::Credit,
                Case::Sweep,
                Case::Rebuild,
            ] {
                trace.run_case(&config, &mut out, case, Stage::Timing)?;
                if matches!(case, Case::Credit | Case::Sweep | Case::Rebuild) {
                    trace.run_case(&config, &mut out, case, Stage::Metrics)?;
                }
            }
            Evidence::run(&config, &mut out, seed)?;
        }
        out.finish()
    }
}
