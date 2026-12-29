//! NUMA placement on fresh VM reservations. See benches/README.md for
//! measurement boundaries and the strict two-node recipe.

use std::{
    alloc::Layout,
    env,
    hint::black_box,
    io::{Error, Result},
    mem::MaybeUninit,
    path::Path,
    slice::{from_raw_parts, from_raw_parts_mut},
    time::{Duration, Instant},
};

use allocx_bench::{
    BenchConfig, Comparison, Datum, Observation, Output, RunInputs, Stage, Workload,
    pin_current_worker,
};
use allocx_core::AllocRequest;
use allocx_numa::{
    DegradationReason, Enforcement, NodeSet, NumaPolicy, NumaSetup, NumaVmSource, PlacementOutcome,
    PlacementPolicy, PlacementReport, PlacementResult, PolicyKind,
};
use allocx_source::{Extent, ExtentSource};
use allocx_vm::{PageState, VmMode, VmOptions, VmPlacementQueryError, VmPlan, VmSource};

const STRIDE: usize = 64;

const PASSES: u64 = 4;

const TRIALS: u64 = 5;

const MAX_BYTES: usize = 128 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    FirstTouch,
    Read,
    Survey,
}

struct Case<'a> {
    id: &'static str,
    operation: Operation,
    policy: NumaPolicy<'a>,
    enforcement: Enforcement,
}

struct Input {
    pages: usize,
    page_size: usize,
    bytes: usize,
    request: AllocRequest,
    target: usize,
    reader: Option<usize>,
}

#[derive(Clone, Copy)]
enum Location {
    Sampled(usize),
    Unsupported(&'static str),
}

struct Trial {
    target: Option<usize>,
    report: PlacementReport,
    observed: Location,
    elapsed: Duration,
    datum: Datum,
}

fn node(inputs: &RunInputs, key: &str) -> Result<usize> {
    inputs
        .params
        .get(key)
        .and_then(|v| v.parse().ok())
        .filter(|&v| v < NodeSet::max_node_mask_bits())
        .ok_or_else(|| Error::other(format!("missing or invalid --param {key}")))
}

impl Input {
    fn parse(inputs: &RunInputs) -> Result<Self> {
        let [cpu] = inputs.cpus[..] else {
            return Err(Error::other("NUMA requires one pinned CPU"));
        };
        if inputs.threads != 1
            || inputs
                .params
                .keys()
                .any(|k| !matches!(k.as_str(), "target-node" | "reader-node"))
        {
            return Err(Error::other("unexpected NUMA configuration"));
        }
        pin_current_worker(cpu)?;
        let target = if inputs.part == "native" && !inputs.params.contains_key("target-node") {
            0
        } else {
            node(inputs, "target-node")?
        };
        let reader = match inputs.part.as_str() {
            "native" if !inputs.params.contains_key("reader-node") => None,
            "remote" | "guest" => {
                let reader = node(inputs, "reader-node")?;
                let path = format!("/sys/devices/system/node/node{reader}/cpu{cpu}");
                if reader == target || !Path::new(&path).is_dir() {
                    return Err(Error::other(format!(
                        "need distinct nodes and pinned CPU {cpu} on reader node {reader}"
                    )));
                }
                Some(reader)
            }
            _ => return Err(Error::other("invalid NUMA part or reader-node")),
        };
        if inputs.part == "guest" && (inputs.size != "smoke" || inputs.seeds != [1]) {
            return Err(Error::other("guest evidence requires smoke, seed 1"));
        }
        let page_size = VmPlan::try_new(1, VmMode::Flat, VmOptions::default())
            .map_err(Error::other)?
            .page_size();
        let pages = match (inputs.size.as_str(), inputs.items) {
            ("smoke", None) => (1 << 20) / page_size,
            ("small", None) => MAX_BYTES / page_size,
            ("custom", Some(pages)) => pages,
            _ => return Err(Error::other("expected smoke, small or explicit page count")),
        };
        let bytes = pages
            .checked_mul(page_size)
            .filter(|&n| n > 0 && n <= MAX_BYTES && page_size.is_multiple_of(STRIDE))
            .ok_or_else(|| Error::other("need 1 page to 128 MiB with 64-byte aligned pages"))?;
        if inputs
            .memory_bytes
            .is_some_and(|limit| (bytes + pages) as u64 > limit)
        {
            return Err(Error::other(
                "NUMA mapping and flat metadata exceed memory limit",
            ));
        }
        let layout = Layout::from_size_align(bytes, page_size).map_err(Error::other)?;
        let request = AllocRequest::try_new(layout).map_err(Error::other)?;
        Ok(Self {
            pages,
            page_size,
            bytes,
            request,
            target,
            reader,
        })
    }

    fn observe(&self, source: &NumaVmSource<'_>, extent: &Extent) -> Result<Location> {
        let base = extent.base();
        if self.reader.is_none() {
            return match source.observe_placement(base) {
                Ok(sample) => Ok(Location::Sampled(sample.node_id)),
                Err(VmPlacementQueryError::Unavailable) => {
                    Ok(Location::Unsupported("placement query unavailable"))
                }
                Err(VmPlacementQueryError::Unsupported) => {
                    Ok(Location::Unsupported("placement query unsupported"))
                }
                Err(error) => Err(Error::other(error)),
            };
        }
        // Neither policy acceptance nor an allowed mask proves physical
        // placement. Strict trials query every touched page before the scan.
        let mut last = None;
        for offset in (0..self.bytes).step_by(self.page_size) {
            // SAFETY: the full reservation is leased, offset is in bounds.
            let address = unsafe { base.add(offset) };
            let observed = source
                .observe_placement(address)
                .map_err(Error::other)?
                .node_id;
            if observed != self.target {
                return Err(Error::other(format!(
                    "expected node {} at offset {offset}, observed {observed}",
                    self.target
                )));
            }
            last = Some(Location::Sampled(observed));
        }
        last.ok_or_else(|| Error::other("no observed pages"))
    }
}

fn marker(seed: u64) -> u8 {
    1 + (seed % 251) as u8
}

fn read_scan(bytes: &[u8]) -> u64 {
    let mut sum = 0;
    for _ in 0..PASSES {
        for line in black_box(bytes).as_chunks::<STRIDE>().0 {
            sum += u64::from(line[0]);
        }
    }
    black_box(sum)
}

impl Case<'_> {
    fn workload(&self, input: &Input, seed: u64) -> Workload<'static> {
        let pages = input.pages as u64;
        let loads = PASSES * (input.bytes / STRIDE) as u64;
        // Closed-form oracle: first page contains marker, next marker+1, etc.
        let marks = pages * u64::from(marker(seed)) + pages / 2;
        let checksum = marks * PASSES * (input.page_size / STRIDE) as u64;
        let (unit, expected) = match self.operation {
            Operation::FirstTouch => (
                "page",
                Datum {
                    units_per_iter: pages,
                    digest: marks,
                },
            ),
            Operation::Read => (
                "byte-load",
                Datum {
                    units_per_iter: loads,
                    digest: checksum,
                },
            ),
            Operation::Survey => (
                "lease",
                Datum {
                    units_per_iter: TRIALS,
                    digest: checksum * TRIALS,
                },
            ),
        };
        let setup = match self.operation {
            Operation::FirstTouch => {
                "fresh lease; time one first byte write per page; exclude VM, query and release"
            }
            Operation::Read => {
                "initialized lease; time 4 scans, 1 byte per 64 B stride; exclude VM, touch, query and release"
            }
            Operation::Survey => {
                "five cold leases; touch, observe, scan, release and close; no timing"
            }
        };
        let trace_digest = self
            .id
            .bytes()
            .map(u64::from)
            .chain([
                pages,
                input.page_size as u64,
                input.target as u64,
                input.reader.map_or(u64::MAX, |n| n as u64),
                PASSES,
                STRIDE as u64,
            ])
            .fold(seed, |state, element| {
                state.rotate_left(9).wrapping_add(element)
            });
        Workload {
            id: self.id,
            lane: if self.operation == Operation::Survey {
                Stage::Metrics
            } else {
                Stage::Timing
            },
            seed,
            items: pages,
            setup,
            unit,
            trace_digest,
            expected,
            allocator: match (input.reader, self.policy) {
                (Some(_), NumaPolicy::Default) => "NumaVmSource:inherit-membind",
                (Some(_), _) => "NumaVmSource:strict-bind",
                (None, NumaPolicy::Default) => "NumaVmSource:default",
                _ => "NumaVmSource:best-effort",
            },
            comparison: Comparison::Absolute,
        }
    }

    fn measure(
        &self,
        input: &Input,
        source: &NumaVmSource<'_>,
        lease: &PlacementOutcome,
        seed: u64,
    ) -> Result<Trial> {
        if lease.report.requested != self.policy.kind()
            || lease.report != source.placement_report()
            || (self.enforcement == Enforcement::Strict
                && lease.report.result != PlacementResult::Accepted)
            || lease.extent.len() != input.bytes
            || source.committed_bytes() != Some(input.bytes)
            || !source.page_states().iter().all(|s| s == PageState::Leased)
        {
            return Err(Error::other("invalid lease or NUMA policy report"));
        }
        // SAFETY: unique live extent of exactly input.bytes. ExtentSource
        // does not promise initialization; do not form a byte slice yet.
        let bytes = unsafe {
            from_raw_parts_mut(
                lease.extent.base().as_ptr().cast::<MaybeUninit<u8>>(),
                input.bytes,
            )
        };
        let mark = marker(seed);
        let start = Instant::now();
        for (i, page) in black_box(&mut *bytes)
            .chunks_exact_mut(input.page_size)
            .enumerate()
        {
            page[0].write(mark + (i % 2) as u8);
        }
        black_box(&*bytes);
        let first_touch = start.elapsed();
        let mut marks = 0;
        for (i, page) in bytes.chunks_exact_mut(input.page_size).enumerate() {
            // SAFETY: exactly this byte was written for every page above.
            let value = unsafe { page[0].assume_init() };
            if value != mark + (i % 2) as u8 {
                return Err(Error::other("page marker did not survive first touch"));
            }
            marks += u64::from(value);
            if self.operation != Operation::FirstTouch {
                page[1..].fill(MaybeUninit::new(value));
            }
        }
        let observed = input.observe(source, &lease.extent)?;
        let (elapsed, datum) = if self.operation == Operation::FirstTouch {
            (
                first_touch,
                Datum {
                    units_per_iter: input.pages as u64,
                    digest: marks,
                },
            )
        } else {
            // SAFETY: each page's leading byte and entire remaining tail
            // have been initialized. The live lease outlasts the scan.
            let initialized = unsafe { from_raw_parts(bytes.as_ptr().cast::<u8>(), bytes.len()) };
            let start = Instant::now();
            let digest = read_scan(initialized);
            (
                start.elapsed(),
                Datum {
                    units_per_iter: PASSES * (initialized.len() / STRIDE) as u64,
                    digest,
                },
            )
        };
        Ok(Trial {
            target: match self.policy {
                NumaPolicy::Preferred(n) => Some(n),
                NumaPolicy::Bind(_) | NumaPolicy::Interleave(_) => Some(input.target),
                _ => None,
            },
            report: lease.report,
            observed,
            elapsed,
            datum,
        })
    }

    fn cold_trial(&self, input: &Input, seed: u64) -> Result<Trial> {
        let mut metadata = vec![PageState::ReservedFree; input.pages];
        let vm = VmSource::try_new(input.bytes, &mut metadata)
            .map_err(|error| Error::other(error.error()))?;
        let policy = PlacementPolicy::new(self.policy, self.enforcement);
        let mut source = match NumaVmSource::try_new(vm, policy) {
            NumaSetup::Configured(source) => source,
            NumaSetup::Rejected(error) => return Err(Error::other(error.to_string())),
        };
        if source.confirmed_reserved_bytes() != Some(input.bytes)
            || source.committed_bytes() != Some(0)
        {
            return Err(Error::other("reservation is not cold"));
        }
        let lease = source
            .try_acquire_with_report(input.request)
            .map_err(Error::other)?;
        let trial = self.measure(input, &source, &lease, seed);
        // SAFETY: no reference into the unique lease escaped measure, even
        // when observation failed. Return it exactly once to its own source.
        unsafe { source.release_extent(lease.extent) };
        if source.committed_bytes() != Some(input.bytes)
            || !source
                .page_states()
                .iter()
                .all(|s| s == PageState::CommittedFree)
        {
            return Err(Error::other(
                "logical release did not retain committed pages",
            ));
        }
        source.try_close().map_err(Error::other)?;
        if source.confirmed_reserved_bytes() != Some(0) || source.committed_bytes() != Some(0) {
            return Err(Error::other("closed reservation retained storage"));
        }
        trial
    }

    fn batch(
        &self,
        input: &Input,
        spec: &Workload<'_>,
        iterations: usize,
    ) -> Result<(Datum, Duration)> {
        let mut total = Duration::ZERO;
        let mut result = None;
        for _ in 0..iterations {
            let trial = self.cold_trial(input, spec.seed)?;
            if trial.datum.digest != spec.expected.digest
                || trial.datum.units_per_iter != spec.expected.units_per_iter
            {
                return Err(Error::other("timed checksum or operation count mismatch"));
            }
            total += trial.elapsed;
            result = Some(trial.datum);
        }
        Ok((
            result.ok_or_else(|| Error::other("empty timing batch"))?,
            total,
        ))
    }
}

impl Trial {
    fn record(
        &self,
        output: &mut Output,
        spec: &Workload<'_>,
        input: &Input,
        index: u64,
    ) -> Result<()> {
        let mut exact = |stage: &str, key: &str, value: usize, unit: &str| {
            output.observation(
                spec,
                "allocx-numa",
                Observation {
                    stage,
                    key,
                    index,
                    value: Some(value as u128),
                    unit,
                    quality: "exact",
                    reason: "",
                },
            )
        };
        let policy = match self.report.requested {
            PolicyKind::Default => 0,
            PolicyKind::LocalAtFault => 1,
            PolicyKind::Preferred => 2,
            PolicyKind::Bind => 3,
            PolicyKind::Interleave => 4,
        };
        exact("setup", "requested_policy", policy, "code")?;
        let degraded = match self.report.result {
            PlacementResult::Accepted => 0,
            PlacementResult::Degraded(reason) => {
                let code = match reason {
                    DegradationReason::UnsupportedBackend => 1,
                    DegradationReason::BackendRejected => 2,
                };
                exact("setup", "degradation_reason", code, "code")?;
                1
            }
        };
        exact("setup", "placement_result", degraded, "code")?;
        exact("first-touch", "page_bytes", input.page_size, "byte")?;
        exact("first-touch", "pages_written", input.pages, "page")?;
        let stage = if let Some(reader) = input.reader {
            exact("remote-read", "target_node", input.target, "node")?;
            exact("remote-read", "reader_node", reader, "node")?;
            exact("remote-read", "pages_queried", input.pages, "page")?;
            "remote-read"
        } else {
            if let Some(node) = self.target {
                exact("setup", "target_node", node, "node")?;
            }
            exact("read", "pages_queried", 1, "page")?;
            "read"
        };
        exact(
            stage,
            "byte_loads",
            self.datum.units_per_iter as usize,
            "load",
        )?;
        exact(stage, "checksum", self.datum.digest as usize, "sum")?;
        let (value, reason) = match self.observed {
            Location::Sampled(node) => (Some(node as u128), ""),
            Location::Unsupported(reason) => (None, reason),
        };
        output.observation(
            spec,
            "allocx-numa",
            Observation {
                stage,
                key: "observed_node",
                index,
                value,
                unit: "node",
                quality: "sampled",
                reason,
            },
        )
    }
}

impl<'a> Case<'a> {
    fn strict(id: &'static str, policy: NumaPolicy<'a>, operation: Operation) -> Self {
        Self {
            id,
            operation,
            policy,
            enforcement: Enforcement::Strict,
        }
    }

    fn best_effort(id: &'static str, policy: NumaPolicy<'a>) -> Self {
        Self {
            id,
            operation: Operation::Survey,
            policy,
            enforcement: Enforcement::BestEffort,
        }
    }

    fn survey(
        &self,
        input: &Input,
        spec: &Workload<'_>,
        mut output: Option<&mut Output>,
    ) -> Result<Datum> {
        let mut datum = Datum {
            units_per_iter: 0,
            digest: 0,
        };
        for index in 1..=TRIALS {
            let trial = self.cold_trial(input, spec.seed)?;
            if trial.datum.digest * TRIALS != spec.expected.digest {
                return Err(Error::other("scan checksum mismatch"));
            }
            if let Some(writer) = output.as_deref_mut() {
                trial.record(writer, spec, input, index)?;
            }
            datum.digest += trial.datum.digest;
            datum.units_per_iter += 1;
        }
        Ok(datum)
    }

    fn run(&self, config: &BenchConfig, input: &Input, output: &mut Output) -> Result<()> {
        for &seed in &config.inputs().seeds {
            let spec = self.workload(input, seed);
            match config.inputs().stage {
                Stage::Plan => output.plan(config, &spec)?,
                Stage::Verify => {
                    let datum = if spec.lane == Stage::Metrics {
                        self.survey(input, &spec, None)?
                    } else {
                        self.batch(input, &spec, 1)?.0
                    };
                    output.check(&spec, datum)?;
                }
                Stage::Timing if spec.lane == Stage::Timing => output.execute_timed(
                    config,
                    &spec,
                    |_| Err(Error::other("no paired NUMA reference")),
                    |n| self.batch(input, &spec, n),
                )?,
                Stage::Metrics if spec.lane == Stage::Metrics => {
                    self.survey(input, &spec, Some(output))?;
                }
                Stage::Timing | Stage::Metrics => {}
                _ => return Err(Error::other("unsupported NUMA stage")),
            }
        }
        Ok(())
    }
}

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!(
            "Run python3 scripts/bench.py run -p allocx-numa --size smoke --out <new-directory>"
        );
        return Ok(());
    };
    if !cfg!(target_os = "linux") {
        return Err(Error::other("NUMA protocol requires Linux"));
    }
    if config.inputs().stage == Stage::Identity {
        println!("1,allocx-numa,numa_ops,placement,linux");
        return Ok(());
    }
    let input = Input::parse(config.inputs())?;
    let width = usize::BITS as usize;
    let mut mask = vec![0; input.target / width + 1];
    mask[input.target / width] = 1usize << (input.target % width);
    let nodes = NodeSet::try_new(&mask).map_err(Error::other)?;
    let default = NumaPolicy::Default;
    let bind = NumaPolicy::Bind(nodes);
    let cases = match config.inputs().part.as_str() {
        "native" => vec![
            Case::strict(
                "numa.default.first-touch.v1",
                default,
                Operation::FirstTouch,
            ),
            Case::strict("numa.default.read.v1", default, Operation::Read),
            Case::strict("numa.native.default.v1", default, Operation::Survey),
            Case::best_effort("numa.native.local.v1", NumaPolicy::LocalAtFault),
            Case::best_effort(
                "numa.native.preferred.v1",
                NumaPolicy::Preferred(input.target),
            ),
            Case::best_effort("numa.native.bind.v1", bind),
            Case::best_effort("numa.native.interleave.v1", NumaPolicy::Interleave(nodes)),
            Case::best_effort(
                "numa.native.preferred-edge.v1",
                NumaPolicy::Preferred(NodeSet::max_node_mask_bits() - 1),
            ),
        ],
        "remote" => vec![
            Case::strict("numa.remote.first-touch.v1", bind, Operation::FirstTouch),
            Case::strict("numa.remote.read.v1", bind, Operation::Read),
            Case::strict("numa.remote.placement.v1", bind, Operation::Survey),
        ],
        // Inherit the external numactl --membind; do not mask a broken
        // guest launch by silently installing our own policy here.
        "guest" if config.inputs().stage != Stage::Timing => vec![Case::strict(
            "numa.guest.remote-read.v1",
            default,
            Operation::Survey,
        )],
        _ => {
            return Err(Error::other(
                "unknown NUMA part or timing requested for guest",
            ));
        }
    };
    let mut output = Output::open(&config)?;
    for case in cases {
        case.run(&config, &input, &mut output)?;
    }
    output.finish()
}
