//! Synthetic protocol check, never a production performance suite.

use std::{
    env,
    hint::black_box,
    io::{Error, Result},
    process::ExitCode,
};

use allocx_bench::{
    BenchConfig, Comparison, Datum, Failure, Observation, Output, Stage, Workload,
    pin_current_worker,
};

struct Case {
    id: &'static str,
    lane: Stage,
    reference: Comparison,
}

const CASES: [Case; 4] = [
    Case {
        id: "protocol.paired.v1",
        lane: Stage::Timing,
        reference: Comparison::Paired("synthetic-reference"),
    },
    Case {
        id: "protocol.absolute.v1",
        lane: Stage::Timing,
        reference: Comparison::Absolute,
    },
    Case {
        id: "protocol.resource.v1",
        lane: Stage::Metrics,
        reference: Comparison::Absolute,
    },
    Case {
        id: "protocol.resource.v1",
        lane: Stage::Failure,
        reference: Comparison::Absolute,
    },
];

fn fold(seed: u64) -> u64 {
    (0..128).fold(seed, |sum, index| {
        black_box(sum).rotate_left(13) ^ black_box(index)
    })
}

fn work(seed: u64, iterations: usize) -> Result<Datum> {
    let mut digest = 0;
    for _ in 0..iterations {
        digest = black_box(fold(black_box(seed)));
    }
    Ok(Datum {
        units_per_iter: 128,
        digest,
    })
}

fn run() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("Run python3 scripts/bench.py self-test --out <new-directory>");
        return Ok(());
    };
    if config.inputs().stage == Stage::Identity {
        println!("1,allocx-bench,protocol_fixture,synthetic,none");
        return Ok(());
    }
    if config.inputs().part != "protocol"
        || config.inputs().threads != 1
        || config.inputs().cpus.len() != 1
    {
        return Err(Error::other("invalid fixture configuration"));
    }
    pin_current_worker(config.inputs().cpus[0])?;
    let mut output = Output::open(&config)?;
    for &seed in &config.inputs().seeds {
        for Case {
            id,
            lane,
            reference,
        } in CASES
        {
            let expected = Datum {
                units_per_iter: 128,
                digest: fold(seed),
            };
            let spec = Workload {
                id,
                lane,
                seed,
                items: 128,
                unit: "operation",
                setup: "synthetic deterministic fold, no allocation",
                allocator: "none",
                trace_digest: seed ^ 128,
                expected,
                comparison: reference,
            };
            match config.inputs().stage {
                Stage::Plan => output.plan(&config, &spec)?,
                Stage::Verify => output.check(&spec, work(seed, 1)?)?,
                stage if stage == lane => match lane {
                    Stage::Timing => {
                        output.execute(&config, &spec, |n| work(seed, n), |n| work(seed, n))?
                    }
                    Stage::Metrics => {
                        output.observation(
                            &spec,
                            "candidate",
                            Observation {
                                stage: "drop",
                                key: "live_bytes",
                                index: 0,
                                value: Some(0),
                                unit: "byte",
                                quality: "exact",
                                reason: "",
                            },
                        )?;
                        output.observation(
                            &spec,
                            "candidate",
                            Observation {
                                stage: "drop",
                                key: "pmu",
                                index: 0,
                                value: None,
                                unit: "event",
                                quality: "sampled",
                                reason: "synthetic,\"unsupported\"",
                            },
                        )?;
                    }
                    Stage::Failure => output.failure(
                        &spec,
                        Failure {
                            step: 1,
                            cause: "synthetic-refusal",
                            expected: true,
                            completed: 1,
                            returned: 1,
                            live_before: 0,
                            live_after: 0,
                            digest: expected.digest,
                        },
                    )?,
                    _ => return Err(Error::other("unknown fixture lane")),
                },
                _ => {}
            }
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
