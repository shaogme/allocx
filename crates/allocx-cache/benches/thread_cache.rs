//! Repository-only ThreadCache benchmark. See benches/README.md.
#[path = "thread_cache/fixture.rs"]
mod fixture;
#[path = "thread_cache/load.rs"]
mod load;
#[path = "thread_cache/team.rs"]
mod team;

use std::{
    env,
    io::{Error, Result},
    time::Duration,
};

use allocx_bench::{BenchConfig, Comparison, Datum, Observation, Output, Stage, Workload};

use fixture::{Contract, Instance, Policy};
use load::{Case, Trace};
use team::{Sample, Team};

const OWNERS: usize = Contract::owners();

const LOCAL: &[Case] = &[
    Case::Hit,
    Case::Cold,
    Case::Bypass,
    Case::Late,
    Case::Credit,
    Case::Refill,
];
const WORKERS: &[Case] = &[
    Case::Credit,
    Case::Refill,
    Case::Foreign,
    Case::RegistryFull,
    Case::Idle,
    Case::Exit,
];
const MANAGED: &[Case] = &[Case::Handoff];

type Fixtures<const A: bool> = [Instance<A>; 3];

static PLAIN: Fixtures<false> = [const { Instance::new() }; 3];
static CHECKED: Fixtures<true> = [const { Instance::new() }; 3];

static LIMITED: Instance<true, 1> = Instance::new();

fn reference(case: Case) -> Option<Policy> {
    match case {
        Case::Credit => Some(Policy::Single),
        Case::Refill => Some(Policy::Credits),
        _ => None,
    }
}

fn observations(
    out: &mut Output,
    work: &Workload<'_>,
    trace: Trace,
    policy: Policy,
    run: Sample,
) -> Result<()> {
    let before = run.before.state;
    let held = run.held.state;
    let after = run.after.state;
    let implementation = policy.name();
    let mut emit = |stage, key, index, unit, value: usize| {
        out.observation(
            work,
            implementation,
            Observation {
                stage,
                key,
                index,
                unit,
                value: Some(value as u128),
                quality: "exact",
                reason: "",
            },
        )
    };
    let registrations = match trace.case() {
        Case::Bypass => 0,
        Case::RegistryFull => 1,
        Case::Cold => trace.total(),
        Case::Late => 2 * trace.total(),
        _ => trace.workers(),
    };
    let (owner_limit, denied) = if trace.case() == Case::RegistryFull {
        (1, trace.workers() - 1)
    } else {
        (OWNERS, 0)
    };
    emit("setup", "workers", 0, "threads", trace.workers())?;
    emit("setup", "owner_limit", 0, "slots", owner_limit)?;
    emit(
        "setup",
        "class_slots_per_owner",
        0,
        "slots",
        Contract::slots(),
    )?;
    emit(
        "setup",
        "budget",
        0,
        "bytes",
        Contract::limit().block_bytes(),
    )?;
    emit(
        "setup",
        "high_water",
        0,
        "bytes",
        Contract::limit().high_bytes(),
    )?;
    emit(
        "setup",
        "low_water",
        0,
        "bytes",
        Contract::limit().low_bytes(),
    )?;
    emit("run", "registrations", 0, "contexts", registrations)?;
    emit("run", "requests", 0, "pairs", trace.total())?;
    // Every registration and allocation is checked. Unexpected failures abort
    // the run rather than entering the denominator as completed operations.
    emit("run", "registration_failures", 0, "contexts", denied)?;
    emit("run", "allocation_failures", 0, "requests", 0)?;
    emit("run", "hits", 0, "requests", after.hits - before.hits)?;
    emit("run", "misses", 0, "requests", after.misses - before.misses)?;
    emit(
        "run",
        "foreign_returns",
        0,
        "blocks",
        after.foreign_returns - before.foreign_returns,
    )?;
    emit(
        "run",
        "tls_bypass",
        0,
        "requests",
        after.tls_fallback - before.tls_fallback,
    )?;
    emit(
        "run",
        "refilled",
        0,
        "blocks",
        after.refilled - before.refilled,
    )?;
    emit(
        "run",
        "budget_attempts",
        0,
        "attempts",
        after.budget_attempts - before.budget_attempts,
    )?;
    emit(
        "run",
        "budget_rejections",
        0,
        "attempts",
        after.rejected - before.rejected,
    )?;
    emit(
        "run",
        "pressure_entries",
        0,
        "events",
        after.pressure_epoch - before.pressure_epoch,
    )?;
    for i in 0..2 {
        let index = i as u64;
        emit(
            "setup",
            "class_limit",
            index,
            "bytes",
            Contract::limit().class_bytes()[i],
        )?;
        emit(
            "run",
            "class_rejections",
            index,
            "attempts",
            after.class_rejected[i] - before.class_rejected[i],
        )?;
        emit("paused", "cached", index, "blocks", held.cached_blocks[i])?;
        emit(
            "paused",
            "class_charged",
            index,
            "bytes",
            held.class_charged[i],
        )?;
    }
    emit("paused", "retained", 0, "bytes", held.retained_bytes)?;
    emit("paused", "credits", 0, "bytes", held.credit_bytes)?;
    emit(
        "paused",
        "charged",
        0,
        "bytes",
        held.charged_bytes.expect("budget"),
    )?;
    emit(
        "paused",
        "upstream_live",
        0,
        "blocks",
        run.held.allocations - run.held.releases,
    )?;
    emit(
        "joined",
        "handoffs",
        0,
        "contexts",
        after.handoffs - before.handoffs,
    )?;
    emit(
        "joined",
        "reclaim_requests",
        0,
        "epochs",
        after.epoch - before.epoch,
    )?;
    emit("joined", "poll_or_claim_steps", 0, "steps", run.steps)?;
    emit(
        "joined",
        "upstream_allocations",
        0,
        "blocks",
        run.after.allocations - run.before.allocations,
    )?;
    emit(
        "joined",
        "upstream_returns",
        0,
        "blocks",
        run.after.releases - run.before.releases,
    )?;
    emit("joined", "retained", 0, "bytes", after.retained_bytes)?;
    emit(
        "joined",
        "charged",
        0,
        "bytes",
        after.charged_bytes.expect("budget"),
    )
}

fn workload(config: &BenchConfig, output: &mut Output, trace: Trace, seed: u64) -> Result<()> {
    let args = config.inputs();
    let case = trace.case();
    let candidate = case.policy();
    let control = reference(case);
    let setup = format!(
        "{}; {} workers x {} pairs 48/192B align16, write+read first byte; {}, fixed 98304B instance budget; {}",
        case.setup(),
        trace.workers(),
        trace.per_owner(),
        candidate.name(),
        if case == Case::RegistryFull {
            "untimed, one-slot registry"
        } else if case.lifecycle() {
            "untimed, snapshot after manual epoch"
        } else {
            "first worker start to last finish, no spawn/join"
        },
    );
    let (trace_digest, expected) = trace.oracle();
    let team = Team::new(&args.cpus, trace);
    let timing = |policy: Policy, reps| -> Result<(Datum, Duration)> {
        let result = team.sample(&PLAIN[policy as usize], policy, reps)?;
        Ok((result.datum, result.elapsed))
    };
    let audit = |policy: Policy| {
        if case == Case::RegistryFull {
            team.sample(&LIMITED, policy, 1)
        } else {
            team.sample(&CHECKED[policy as usize], policy, 1)
        }
    };
    let lanes: &[_] = if case.lifecycle() || case == Case::RegistryFull {
        &[Stage::Metrics]
    } else {
        &[Stage::Timing, Stage::Metrics]
    };
    for &lane in lanes {
        let work = Workload {
            id: case.name(),
            lane,
            seed,
            items: trace.total() as u64,
            unit: "pair",
            setup: &setup,
            allocator: "ThreadCache/HostSystem",
            trace_digest,
            expected,
            comparison: control.map_or(Comparison::Absolute, |p| Comparison::Paired(p.name())),
        };
        match args.stage {
            Stage::Plan => output.plan(config, &work)?,
            Stage::Verify => {
                if let Some(policy) = control {
                    let other = audit(policy)?;
                    Contract::require(other.datum.digest == expected.digest, "reference mismatch")?;
                }
                output.check(&work, audit(candidate)?.datum)?;
            }
            Stage::Timing if lane == Stage::Timing => output.execute_timed(
                config,
                &work,
                |n| timing(control.expect("paired"), n),
                |n| timing(candidate, n),
            )?,
            Stage::Metrics if lane == Stage::Metrics => {
                for policy in control.into_iter().chain([candidate]) {
                    observations(output, &work, trace, policy, audit(policy)?)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("Use scripts/bench.py run -p allocx-cache --bench thread_cache");
        return Ok(());
    };
    let args = config.inputs();
    let managed = cfg!(feature = "managed-retire");
    if args.stage == Stage::Identity {
        let (variant, capability) = if managed {
            ("managed", "thread-local.managed-retire")
        } else {
            ("tls", "thread-local")
        };
        println!("1,allocx-cache,thread_cache,{variant},{capability}");
        return Ok(());
    }
    Contract::require(
        args.threads == args.cpus.len(),
        "one CPU per worker required",
    )?;
    let cases = match (args.part.as_str(), args.threads) {
        ("local", 1) if !managed => LOCAL,
        ("workers", 2..=OWNERS) if !managed => WORKERS,
        ("workers", 2..=OWNERS) => MANAGED,
        _ => return Err(Error::other("local: one CPU; workers: 2..=16 CPUs")),
    };
    let items = match (args.size.as_str(), args.items) {
        ("smoke", None) => 64,
        ("small", None) => 4096,
        ("custom", Some(n @ 1..=65_536)) => n,
        _ => return Err(Error::other("expected smoke/small or --items 1..=65536")),
    };
    Contract::require(
        args.memory_bytes
            .is_none_or(|b| b >= (4 + args.threads as u64 * 2) << 20),
        "insufficient memory for worker stacks",
    )?;
    for policy in [Policy::Single, Policy::Credits, Policy::Refill] {
        if args.stage == Stage::Timing {
            PLAIN[policy as usize].init(policy)?;
        } else if args.stage != Stage::Plan {
            CHECKED[policy as usize].init(policy)?;
        }
    }
    if cases.contains(&Case::RegistryFull) && matches!(args.stage, Stage::Verify | Stage::Metrics) {
        LIMITED.init(Policy::Single)?;
    }
    let mut out = Output::open(&config)?;
    for &seed in &args.seeds {
        for &case in cases {
            workload(
                &config,
                &mut out,
                Trace::new(case, seed, items, args.threads),
                seed,
            )?;
        }
    }
    out.finish()
}
