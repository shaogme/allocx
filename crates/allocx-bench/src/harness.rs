use std::{
    fs::{File, OpenOptions},
    io::{BufWriter, Error, Result, Write},
    path::Path,
    time::{Duration, Instant},
};

use crate::{BenchConfig, Stage};

/// How a workload is compared.
#[derive(Clone, Copy, Debug)]
pub enum Comparison {
    /// No semantic reference; report absolute measurements.
    Absolute,
    /// Alternate both orders against this named semantic reference.
    Paired(&'static str),
}

/// One logical trajectory's result, independent of how often the trajectory repeats.
#[derive(Clone, Copy, Debug)]
pub struct Datum {
    /// Number of units (operations, input items, or another case-defined denominator).
    pub units_per_iter: u64,
    /// Deterministic, content-derived result identifier for one trajectory.
    pub digest: u64,
}

/// Plan metadata supplied by the suite, not guessed from collected samples.
pub struct Workload<'a> {
    /// Stable case ID representing the trajectory and units.
    pub id: &'a str,
    /// Stage that will consume this planned case.
    pub lane: Stage,
    /// Finite deterministic seed.
    pub seed: u64,
    /// Work size, in logical items.
    pub items: u64,
    /// Named unit shared by both arms.
    pub unit: &'a str,
    /// Setup/teardown description.
    pub setup: &'a str,
    /// Allocation domain or allocator policy.
    pub allocator: &'a str,
    /// Fingerprint of the prepared operations.
    pub trace_digest: u64,
    /// Expected final logical result and unit count, determined outside the timed loop.
    pub expected: Datum,
    /// Reference choice, if one exists.
    pub comparison: Comparison,
}

/// Individual non-timing measurement.
pub struct Observation<'a> {
    /// Stage of the measured state, e.g. prefill or drop.
    pub stage: &'a str,
    /// Stable metric key.
    pub key: &'a str,
    /// Bucket/worker or other explicit index.
    pub index: u64,
    /// Value in the declared unit, or None if not supported.
    pub value: Option<u128>,
    /// Explicit unit.
    pub unit: &'a str,
    /// One of exact, sampled and estimated.
    pub quality: &'a str,
    /// Why an unsupported measurement has no value.
    pub reason: &'a str,
}

/// Expected refusal or failure-injection observation.
pub struct Failure<'a> {
    /// Lookup or operation index of the expected refusal.
    pub step: u64,
    /// Classified cause.
    pub cause: &'a str,
    /// Whether this refusal matches the plan.
    pub expected: bool,
    /// Operations completed on the original trajectory.
    pub completed: u64,
    /// Returned input count.
    pub returned: u64,
    /// Observed live request bytes before refusal.
    pub live_before: u64,
    /// Observed live request bytes after refusal.
    pub live_after: u64,
    /// Logical result of the executed prefix.
    pub digest: u64,
}

struct Clocked {
    elapsed: Duration,
    iterations: usize,
    datum: Datum,
}

struct Trial {
    phase: &'static str,
    pair: usize,
    order: &'static str,
    side: &'static str,
    implementation: &'static str,
    clocked: Clocked,
}

/// UTF-8 result writer. Never opens an existing file.
pub struct Records(BufWriter<File>);

impl Records {
    /// Open a new shard and emit its header.
    pub fn create(path: &Path, header: &[&str]) -> Result<Self> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let mut records = Self(BufWriter::new(file));
        records.row(header)?;
        Ok(records)
    }

    /// Write one RFC 4180-escaped row terminated by LF.
    pub fn row(&mut self, fields: &[&str]) -> Result<()> {
        write_row(&mut self.0, fields)
    }

    /// Flush the shard and surface output errors.
    pub fn finish(mut self) -> Result<()> {
        self.0.flush()
    }
}

/// One private process shard with the columns of the shared protocol.
pub struct Output {
    records: Records,
    stage: Stage,
}

impl Output {
    /// Open the one shard corresponding to this invocation's stage.
    pub fn open(config: &BenchConfig) -> Result<Self> {
        let (file, columns): (&str, &[&str]) = match config.inputs().stage {
            Stage::Plan => (
                "plan",
                &[
                    "case_id",
                    "seed",
                    "lane",
                    "items",
                    "setup",
                    "allocator",
                    "comparator",
                    "unit",
                    "units_per_iter",
                    "trace_digest",
                    "expected_digest",
                    "expected_pairs",
                ],
            ),
            Stage::Verify => (
                "checks",
                &["case_id", "seed", "lane", "digest", "units_per_iter"],
            ),
            Stage::Timing | Stage::Tail => (
                "samples",
                &[
                    "case_id",
                    "seed",
                    "lane",
                    "phase",
                    "pair",
                    "order",
                    "side",
                    "implementation",
                    "iterations",
                    "units",
                    "elapsed_ns",
                    "digest",
                    "status",
                    "reason",
                    "op_index",
                ],
            ),
            Stage::Metrics | Stage::Space | Stage::Structure | Stage::Pmu => (
                "metrics",
                &[
                    "case_id",
                    "seed",
                    "lane",
                    "implementation",
                    "stage",
                    "metric",
                    "index",
                    "value",
                    "unit",
                    "quality",
                    "status",
                    "reason",
                ],
            ),
            Stage::Failure => (
                "failures",
                &[
                    "case_id",
                    "seed",
                    "lane",
                    "step",
                    "cause",
                    "expected",
                    "completed",
                    "returned",
                    "live_before",
                    "live_after",
                    "digest",
                ],
            ),
            Stage::Identity => return Err(Error::other("identity does not write a shard")),
        };
        Ok(Self {
            records: Records::create(&config.inputs().out.join(format!("{file}.csv")), columns)?,
            stage: config.inputs().stage,
        })
    }

    /// Record one planned case. Requests for absent tracks must not silently succeed with no case.
    pub fn plan(&mut self, config: &BenchConfig, workload: &Workload<'_>) -> Result<()> {
        let pairs = if matches!(workload.lane, Stage::Timing | Stage::Tail) {
            config.inputs().pairs_per_seed
        } else {
            0
        };
        self.records.row(&[
            workload.id,
            &workload.seed.to_string(),
            workload.lane.name(),
            &workload.items.to_string(),
            workload.setup,
            workload.allocator,
            comparator(workload),
            workload.unit,
            &workload.expected.units_per_iter.to_string(),
            &workload.trace_digest.to_string(),
            &workload.expected.digest.to_string(),
            &pairs.to_string(),
        ])
    }

    /// Check and record a deterministic verification result.
    pub fn check(&mut self, workload: &Workload<'_>, datum: Datum) -> Result<()> {
        verify(workload, datum)?;
        self.records.row(&[
            workload.id,
            &workload.seed.to_string(),
            workload.lane.name(),
            &datum.digest.to_string(),
            &datum.units_per_iter.to_string(),
        ])
    }

    /// Write an observation. An unavailable value is never a numeric zero.
    pub fn observation(
        &mut self,
        workload: &Workload<'_>,
        implementation: &str,
        row: Observation<'_>,
    ) -> Result<()> {
        self.records.row(&[
            workload.id,
            &workload.seed.to_string(),
            workload.lane.name(),
            implementation,
            row.stage,
            row.key,
            &row.index.to_string(),
            &row.value
                .map_or_else(String::new, |value| value.to_string()),
            row.unit,
            row.quality,
            if row.value.is_some() {
                "ok"
            } else {
                "unsupported"
            },
            row.reason,
        ])
    }

    /// Write one expected refusal or the result of failure injection.
    pub fn failure(&mut self, workload: &Workload<'_>, row: Failure<'_>) -> Result<()> {
        self.records.row(&[
            workload.id,
            &workload.seed.to_string(),
            workload.lane.name(),
            &row.step.to_string(),
            row.cause,
            if row.expected { "true" } else { "false" },
            &row.completed.to_string(),
            &row.returned.to_string(),
            &row.live_before.to_string(),
            &row.live_after.to_string(),
            &row.digest.to_string(),
        ])
    }

    /// Measure two implementations across balanced AA/XX/AX controls, or a single
    /// absolute implementation. Callbacks must execute the full trajectory once per
    /// requested iteration, preserve the declared reset boundary, and return one
    /// trajectory's digest and denominator. Input setup and checks should not be
    /// counted unless the case contract says they are part of the operation.
    ///
    /// Each call is independent. Short pairs are rejected together, and a later
    /// process must not treat any of their arms as successful evidence.
    pub fn execute(
        &mut self,
        config: &BenchConfig,
        work: &Workload<'_>,
        mut reference: impl FnMut(usize) -> Result<Datum>,
        mut candidate: impl FnMut(usize) -> Result<Datum>,
    ) -> Result<()> {
        self.execute_timed(
            config,
            work,
            |iterations| time_callback(&mut reference, iterations),
            |iterations| time_callback(&mut candidate, iterations),
        )
    }

    /// Measure a workload whose setup or teardown must run outside its timing spans.
    ///
    /// Each callback must execute exactly the requested number of complete trajectories,
    /// return one trajectory's datum, and report the sum of non-overlapping monotonic
    /// elapsed spans inside that invocation. Sum wall-clock spans, not times of parallel
    /// workers. Prepare fresh state and verify or dispose of it outside measured spans
    /// when the workload contract excludes that work. Calibration, minimum batch checks,
    /// controls and retries operate on the reported time. Use [Self::execute] when the
    /// entire callback is the work, to avoid per-operation clock overhead.
    pub fn execute_timed(
        &mut self,
        config: &BenchConfig,
        work: &Workload<'_>,
        mut reference: impl FnMut(usize) -> Result<(Datum, Duration)>,
        mut candidate: impl FnMut(usize) -> Result<(Datum, Duration)>,
    ) -> Result<()> {
        let is_tail = self.stage == Stage::Tail;
        if self.stage != work.lane
            || (!is_tail && self.stage != Stage::Timing)
            || work.expected.units_per_iter == 0
        {
            return Err(Error::other("invalid execution lane or denominator"));
        }
        let paired = matches!(work.comparison, Comparison::Paired(_)) && !is_tail;
        if paired && !config.inputs().pairs_per_seed.is_multiple_of(4) {
            return Err(Error::other("paired count must be a multiple of four"));
        }
        warm(&mut candidate, work, config.inputs().warmup)?;
        let mut nx = if is_tail {
            1
        } else {
            calibrate(&mut candidate, work, config.inputs().batch)?
        };
        let mut na = if paired {
            warm(&mut reference, work, config.inputs().warmup)?;
            calibrate(&mut reference, work, config.inputs().batch)?
        } else {
            1
        };
        if !paired {
            for pair in 0..config.inputs().pairs_per_seed {
                let mut clocked = measure(&mut candidate, nx, work)?;
                for _ in 0..8 {
                    if is_tail || clocked.elapsed >= config.inputs().batch {
                        break;
                    }
                    emit(
                        self,
                        work,
                        Trial {
                            phase: "absolute",
                            pair,
                            order: "single",
                            side: "single",
                            implementation: "candidate",
                            clocked,
                        },
                        "rejected",
                        "short-batch",
                    )?;
                    nx = bump(nx)?;
                    clocked = measure(&mut candidate, nx, work)?;
                }
                if clocked.elapsed.is_zero()
                    || (!is_tail && clocked.elapsed < config.inputs().batch)
                {
                    return Err(Error::other("absolute batch below minimum"));
                }
                emit(
                    self,
                    work,
                    Trial {
                        phase: "absolute",
                        pair,
                        order: "single",
                        side: "single",
                        implementation: "candidate",
                        clocked,
                    },
                    "ok",
                    "",
                )?;
            }
            return Ok(());
        }
        for phase in ["AA", "XX", "AX"] {
            let total = if phase == "AX" {
                config.inputs().pairs_per_seed
            } else {
                config.inputs().pairs_per_seed / 2
            };
            for pair in 0..total {
                let reverse = pair % 2 == 1;
                let first = order(phase, true, reverse);
                let second = order(phase, false, reverse);
                let order = if reverse { "reverse" } else { "forward" };
                let mut completed = false;
                for _ in 0..9 {
                    let mut take = |side, implementation| -> Result<Trial> {
                        let clocked = if implementation == "reference" {
                            measure(&mut reference, na, work)?
                        } else {
                            measure(&mut candidate, nx, work)?
                        };
                        Ok(Trial {
                            phase,
                            pair,
                            order,
                            side,
                            implementation,
                            clocked,
                        })
                    };
                    let left = take(if reverse { "b" } else { "a" }, first)?;
                    let right = take(if reverse { "a" } else { "b" }, second)?;
                    let ok = left.clocked.elapsed >= config.inputs().batch
                        && right.clocked.elapsed >= config.inputs().batch;
                    let (status, reason) = if ok {
                        ("ok", "")
                    } else {
                        ("rejected", "short-batch")
                    };
                    emit(self, work, left, status, reason)?;
                    emit(self, work, right, status, reason)?;
                    if ok {
                        completed = true;
                        break;
                    }
                    if first == "reference" || second == "reference" {
                        na = bump(na)?;
                    }
                    if first == "candidate" || second == "candidate" {
                        nx = bump(nx)?;
                    }
                }
                if !completed {
                    return Err(Error::other(
                        "paired batch below minimum after recalibration",
                    ));
                }
            }
        }
        Ok(())
    }

    /// Flush this complete shard.
    pub fn finish(self) -> Result<()> {
        self.records.finish()
    }
}

fn comparator<'a>(workload: &'a Workload<'_>) -> &'a str {
    match workload.comparison {
        Comparison::Absolute => "",
        Comparison::Paired(label) => label,
    }
}

fn verify(workload: &Workload<'_>, datum: Datum) -> Result<()> {
    if datum.digest != workload.expected.digest
        || datum.units_per_iter != workload.expected.units_per_iter
    {
        return Err(Error::other(format!(
            "{} result/units differ from the plan",
            workload.id
        )));
    }
    Ok(())
}

fn time_callback(
    operation: &mut impl FnMut(usize) -> Result<Datum>,
    iterations: usize,
) -> Result<(Datum, Duration)> {
    let start = Instant::now();
    let datum = operation(iterations)?;
    Ok((datum, start.elapsed()))
}

fn measure(
    operation: &mut impl FnMut(usize) -> Result<(Datum, Duration)>,
    iterations: usize,
    workload: &Workload<'_>,
) -> Result<Clocked> {
    let start = Instant::now();
    let (datum, elapsed) = operation(iterations)?;
    if elapsed > start.elapsed() {
        return Err(Error::other("reported spans exceed callback wall time"));
    }
    verify(workload, datum)?;
    Ok(Clocked {
        elapsed,
        iterations,
        datum,
    })
}

fn warm(
    operation: &mut impl FnMut(usize) -> Result<(Datum, Duration)>,
    workload: &Workload<'_>,
    duration: Duration,
) -> Result<()> {
    let start = Instant::now();
    while start.elapsed() < duration {
        measure(operation, 1, workload)?;
    }
    Ok(())
}

fn bump(count: usize) -> Result<usize> {
    count
        .checked_mul(2)
        .filter(|n| *n <= (1 << 28))
        .ok_or_else(|| Error::other("calibration iteration limit"))
}

fn calibrate(
    operation: &mut impl FnMut(usize) -> Result<(Datum, Duration)>,
    work: &Workload<'_>,
    floor: Duration,
) -> Result<usize> {
    let mut iterations = 1;
    for _ in 0..29 {
        if measure(operation, iterations, work)?.elapsed >= floor {
            return Ok(iterations);
        }
        iterations = bump(iterations)?;
    }
    Err(Error::other("calibration limit"))
}

fn emit(
    output: &mut Output,
    work: &Workload<'_>,
    trial: Trial,
    status: &str,
    reason: &str,
) -> Result<()> {
    let units = (trial.clocked.iterations as u128) * u128::from(trial.clocked.datum.units_per_iter);
    let index = if output.stage == Stage::Tail {
        trial.pair.to_string()
    } else {
        String::new()
    };
    output.records.row(&[
        work.id,
        &work.seed.to_string(),
        work.lane.name(),
        trial.phase,
        &trial.pair.to_string(),
        trial.order,
        trial.side,
        trial.implementation,
        &trial.clocked.iterations.to_string(),
        &units.to_string(),
        &trial.clocked.elapsed.as_nanos().to_string(),
        &trial.clocked.datum.digest.to_string(),
        status,
        reason,
        &index,
    ])
}

fn order(phase: &str, first: bool, reverse: bool) -> &'static str {
    match (phase, first ^ reverse) {
        ("AA", _) | ("AX", true) => "reference",
        _ => "candidate",
    }
}

fn write_row(mut writer: impl Write, fields: &[&str]) -> Result<()> {
    let mut comma = "";
    for field in fields {
        write!(writer, "{comma}")?;
        if field.contains([',', '"', '\r', '\n']) {
            write!(writer, "\"{}\"", field.replace('"', "\"\""))?;
        } else {
            write!(writer, "{field}")?;
        }
        comma = ",";
    }
    writeln!(writer)
}

#[cfg(test)]
#[test]
fn explicit_spans_do_not_count_callback_setup_and_cannot_exceed_wall_time() {
    let datum = Datum {
        units_per_iter: 1,
        digest: 42,
    };
    let workload = Workload {
        id: "span",
        lane: Stage::Timing,
        seed: 1,
        items: 1,
        unit: "op",
        setup: "unmeasured",
        allocator: "none",
        trace_digest: 18,
        expected: datum,
        comparison: Comparison::Absolute,
    };
    let result = measure(
        &mut |count| {
            assert_eq!(count, 3);
            Ok((datum, Duration::ZERO))
        },
        3,
        &workload,
    )
    .expect("the harness uses the reported duration");
    assert_eq!(result.iterations, 3);
    assert!(result.elapsed.is_zero());
    let bad = measure(&mut |_| Ok((datum, Duration::MAX)), 1, &workload);
    assert!(bad.is_err());
}
