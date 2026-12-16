use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::{Error, ErrorKind, Result},
    path::PathBuf,
    str::FromStr,
    time::Duration,
};

/// An invocation of one isolated benchmark process.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stage {
    /// Print the compiled-in suite identity.
    Identity,
    /// Emit the intended cases without sampling.
    Plan,
    /// Check invariants without sampling.
    Verify,
    /// Measure operation batches.
    Timing,
    /// Record per-operation latencies.
    Tail,
    /// Observe allocations or retained state without sampling.
    Space,
    /// Collect non-timing structure counters.
    Structure,
    /// Collect explicitly supported performance-monitoring observations.
    Pmu,
    /// Record custom non-timing observations.
    Metrics,
    /// Exercise expected refusal or fault scenarios.
    Failure,
}

impl Stage {
    /// Stable protocol lane name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Identity => "identity",
            Self::Plan => "plan",
            Self::Verify => "verify",
            Self::Timing => "timing",
            Self::Tail => "tail",
            Self::Space => "space",
            Self::Structure => "structure",
            Self::Pmu => "pmu",
            Self::Metrics => "metrics",
            Self::Failure => "failure",
        }
    }
}

/// Read-only normalized inputs carried by a validated configuration.
#[derive(Debug)]
pub struct RunInputs {
    /// Invoked stage.
    pub stage: Stage,
    /// Private result shard directory.
    pub out: PathBuf,
    /// Declared subset of the matrix.
    pub part: String,
    /// One of smoke, small, full, or custom.
    pub size: String,
    /// Inputs shared by both arms of each pair.
    pub seeds: Vec<u64>,
    /// Samples per seed for the comparison, or absolute batches.
    pub pairs_per_seed: usize,
    /// Warmup per arm outside recorded samples.
    pub warmup: Duration,
    /// Minimum useful time per timing arm.
    pub batch: Duration,
    /// Worker count.
    pub threads: usize,
    /// Allowed worker CPUs. A single entry means single-core placement.
    pub cpus: Vec<usize>,
    /// Explicit scale, or use the suite's sizing rule.
    pub items: Option<usize>,
    /// Last-level cache in bytes when known.
    pub llc_bytes: Option<u64>,
    /// Maximum available bytes when known.
    pub memory_bytes: Option<u64>,
    /// Validated suite-specific parameters.
    pub params: BTreeMap<String, String>,
}

/// Controller-provided inputs. Times are monotonic durations, not wall-clock deadlines.
#[derive(Debug)]
pub struct BenchConfig {
    inputs: RunInputs,
}

fn invalid(label: &str) -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        format!("invalid benchmark {label}"),
    )
}

impl BenchConfig {
    /// Borrow the normalized configuration.
    pub fn inputs(&self) -> &RunInputs {
        &self.inputs
    }

    /// Parse only canonical controller inputs. Cargo's diagnostic-only bare invocation returns None.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Option<Self>> {
        let mut args = args.into_iter().filter(|arg| arg != "--bench");
        let Some(first) = args.next() else {
            return Ok(None);
        };
        if first == "--help" {
            return Ok(None);
        }
        let stage = match first.to_str() {
            Some("identity") => Stage::Identity,
            Some("plan") => Stage::Plan,
            Some("verify") => Stage::Verify,
            Some("timing") => Stage::Timing,
            Some("tail") => Stage::Tail,
            Some("space") => Stage::Space,
            Some("structure") => Stage::Structure,
            Some("pmu") => Stage::Pmu,
            Some("metrics") => Stage::Metrics,
            Some("failure") => Stage::Failure,
            _ => return Err(invalid("stage")),
        };
        let mut values = BTreeMap::new();
        let mut params = BTreeMap::new();
        while let Some(key) = args.next() {
            let name = key.into_string().map_err(|_| invalid("option"))?;
            let value = args.next().ok_or_else(|| invalid(&name))?;
            if name == "--param" {
                let (key, val) = value
                    .to_str()
                    .and_then(|s| s.split_once('='))
                    .ok_or_else(|| invalid(&name))?;
                if params.insert(key.to_owned(), val.to_owned()).is_some() {
                    return Err(invalid("duplicate parameter"));
                }
            } else if values.insert(name.clone(), value).is_some() {
                return Err(invalid(&format!("duplicate option {name}")));
            }
        }
        let part = take(&mut values, "--part", "protocol")?;
        let size = take(&mut values, "--size", "smoke")?;
        let out = values
            .remove("--out")
            .map(PathBuf::from)
            .unwrap_or_default();
        let seeds = parse_list::<u64>(&take(&mut values, "--seeds", "1")?)?;
        let cpus = parse_list::<usize>(&take(&mut values, "--cpus", "")?)?;
        let threads = number(&mut values, "--threads", "1")?;
        let pairs_per_seed = number(&mut values, "--pairs-per-seed", "4")?;
        let warmup_ms = number(&mut values, "--warmup-ms", "0")?;
        let batch_ms = number(&mut values, "--batch-ms", "1")?;
        let items = optional(&mut values, "--items")?;
        let llc_bytes = optional(&mut values, "--llc-bytes")?;
        let memory_bytes = optional(&mut values, "--memory-bytes")?;
        if !values.is_empty()
            || !matches!(size.as_str(), "smoke" | "small" | "full" | "custom")
            || seeds.is_empty()
            || seeds.len() > 32
            || threads == 0
            || pairs_per_seed == 0
            || pairs_per_seed > 256
            || warmup_ms > 60_000
            || !(1..=60_000).contains(&batch_ms)
            || (stage != Stage::Identity && (!out.is_absolute() || !out.is_dir()))
            || (size == "full"
                && (items.is_some() || llc_bytes.is_none() || memory_bytes.is_none()))
        {
            return Err(invalid("configuration"));
        }
        Ok(Some(Self {
            inputs: RunInputs {
                stage,
                out,
                part,
                size,
                seeds,
                pairs_per_seed,
                warmup: Duration::from_millis(warmup_ms),
                batch: Duration::from_millis(batch_ms),
                threads,
                cpus,
                items,
                llc_bytes,
                memory_bytes,
                params,
            },
        }))
    }
}

fn take(values: &mut BTreeMap<String, OsString>, name: &str, default: &str) -> Result<String> {
    values.remove(name).map_or_else(
        || Ok(default.to_owned()),
        |v| v.into_string().map_err(|_| invalid(name)),
    )
}

fn number<T: FromStr>(
    values: &mut BTreeMap<String, OsString>,
    name: &str,
    default: &str,
) -> Result<T> {
    take(values, name, default)?
        .parse()
        .map_err(|_| invalid(name))
}

fn optional<T: FromStr>(values: &mut BTreeMap<String, OsString>, name: &str) -> Result<Option<T>> {
    values
        .remove(name)
        .map(|v| {
            v.to_str()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| invalid(name))
        })
        .transpose()
}

fn parse_list<T: FromStr + Copy + Ord>(text: &str) -> Result<Vec<T>> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let values: Vec<T> = text
        .split(',')
        .map(|v| v.parse().map_err(|_| invalid("list")))
        .collect::<Result<_>>()?;
    let distinct = values.iter().copied().collect::<BTreeSet<_>>();
    if distinct.len() != values.len() {
        return Err(invalid("duplicate list value"));
    }
    Ok(values)
}
