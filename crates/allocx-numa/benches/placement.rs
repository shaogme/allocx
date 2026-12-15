use std::{
    alloc::Layout,
    env,
    hint::black_box,
    process,
    time::{Duration, Instant},
};

use allocx_core::AllocRequest;
use allocx_numa::{
    Enforcement, NumaPolicy, NumaSetup, NumaVmSource, PlacementPolicy, PlacementResult, PolicyKind,
};
use allocx_source::ExtentSource;
use allocx_vm::{PageState, VmPlacementQueryError, VmSource};

const AREA_BYTES: usize = 128 * 1024 * 1024;
const PAGE_METADATA_ENTRIES: usize = AREA_BYTES / 4096 + 1;
const READ_PASSES: usize = 4;
const CACHE_LINE_BYTES: usize = 64;
const TRIALS: usize = 5;

struct TrialResult {
    request: PolicyKind,
    result: PlacementResult,
    placement_query: &'static str,
    observed_node: Option<usize>,
    first_touch: Duration,
    read_bandwidth_mib_per_second: f64,
}

struct NumaPair {
    target_node: usize,
    reader_node: usize,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("NUMA placement benchmark failed: {error}");
        process::exit(1);
    }
}

fn run() -> Result<(), String> {
    match parse_numa_pair()? {
        Some(pair) => run_policy(
            "remote-read",
            PlacementPolicy::new(NumaPolicy::Default, Enforcement::Strict),
            Some(pair),
        ),
        None => {
            run_policy(
                "default",
                PlacementPolicy::new(NumaPolicy::Default, Enforcement::Strict),
                None,
            )?;
            run_policy(
                "preferred-node-0",
                PlacementPolicy::new(NumaPolicy::Preferred(0), Enforcement::Strict),
                None,
            )
        }
    }
}

fn parse_numa_pair() -> Result<Option<NumaPair>, String> {
    let mut arguments = env::args().skip(1).filter(|argument| argument != "--bench");
    let Some(flag) = arguments.next() else {
        return Ok(None);
    };
    if flag != "--target-node" {
        return Err(String::from(
            "expected --target-node followed by --reader-node",
        ));
    }
    let target_node = arguments
        .next()
        .ok_or_else(|| String::from("missing target NUMA node"))?
        .parse::<usize>()
        .map_err(|_| String::from("target NUMA node must be an integer"))?;
    if arguments.next().as_deref() != Some("--reader-node") {
        return Err(String::from(
            "expected --reader-node after target NUMA node",
        ));
    }
    let reader_node = arguments
        .next()
        .ok_or_else(|| String::from("missing reader NUMA node"))?
        .parse::<usize>()
        .map_err(|_| String::from("reader NUMA node must be an integer"))?;
    if arguments.next().is_some() {
        return Err(String::from("unexpected NUMA benchmark arguments"));
    }
    if target_node == reader_node {
        return Err(String::from(
            "remote-read requires distinct target and reader nodes",
        ));
    }
    Ok(Some(NumaPair {
        target_node,
        reader_node,
    }))
}

fn run_policy(
    label: &str,
    policy: PlacementPolicy<'_>,
    pair: Option<NumaPair>,
) -> Result<(), String> {
    for trial in 1..=TRIALS {
        let result = run_trial(policy)?;
        if let Some(pair) = &pair {
            if result.placement_query != "available" {
                return Err(format!(
                    "page placement query was {} for requested node {}",
                    result.placement_query, pair.target_node
                ));
            }
            if result.observed_node != Some(pair.target_node) {
                return Err(format!(
                    "requested memory node {} but observed {:?}",
                    pair.target_node, result.observed_node
                ));
            }
        }
        print_result(label, trial, result, pair.as_ref());
    }
    Ok(())
}

fn run_trial(policy: PlacementPolicy<'_>) -> Result<TrialResult, String> {
    let mut metadata = vec![PageState::ReservedFree; PAGE_METADATA_ENTRIES];
    let vm = VmSource::try_new(AREA_BYTES, &mut metadata)
        .map_err(|error| format!("VM reservation failed: {}", error.error()))?;
    let page_size = vm.page_size();
    let mut source = match NumaVmSource::try_new(vm, policy) {
        NumaSetup::Configured(source) => source,
        NumaSetup::Rejected(error) => return Err(format!("NUMA setup failed: {error}")),
    };
    let layout = Layout::from_size_align(AREA_BYTES, 4096)
        .map_err(|_| String::from("benchmark allocation layout is invalid"))?;
    let request =
        AllocRequest::try_new(layout).map_err(|_| String::from("benchmark request is invalid"))?;
    let outcome = source
        .try_acquire_with_report(request)
        .map_err(|error| format!("VM extent acquisition failed: {error}"))?;
    let base = outcome.extent.base().as_ptr();
    let first_touch_start = Instant::now();
    for offset in (0..AREA_BYTES).step_by(page_size) {
        // SAFETY: The active extent covers AREA_BYTES and this offset stays within it.
        unsafe { base.add(offset).write(black_box(1)) };
    }
    let first_touch = first_touch_start.elapsed();
    let (placement_query, observed_node) = match source.observe_placement(outcome.extent.base()) {
        Ok(observation) => ("available", Some(observation.node_id)),
        Err(VmPlacementQueryError::Unsupported) => ("unsupported", None),
        Err(VmPlacementQueryError::Unavailable) => ("unavailable", None),
        Err(_) => ("error", None),
    };
    let read_start = Instant::now();
    let mut checksum = 0u8;
    for _ in 0..READ_PASSES {
        for offset in (0..AREA_BYTES).step_by(CACHE_LINE_BYTES) {
            // SAFETY: The active extent covers AREA_BYTES and this offset stays within it.
            checksum = checksum.wrapping_add(unsafe { base.add(offset).read() });
        }
    }
    black_box(checksum);
    let read_elapsed = read_start.elapsed();
    unsafe { source.release_extent(outcome.extent) };
    let bytes_read = AREA_BYTES.saturating_mul(READ_PASSES);
    let read_bandwidth_mib_per_second =
        bytes_read as f64 / read_elapsed.as_secs_f64() / (1024.0 * 1024.0);
    Ok(TrialResult {
        request: outcome.report.requested,
        result: outcome.report.result,
        placement_query,
        observed_node,
        first_touch,
        read_bandwidth_mib_per_second,
    })
}

fn print_result(label: &str, trial: usize, result: TrialResult, pair: Option<&NumaPair>) {
    let observed = result
        .observed_node
        .map_or_else(|| String::from("unavailable"), |node| node.to_string());
    let nodes = pair.map_or_else(String::new, |pair| {
        format!(
            " target_node={} reader_node={}",
            pair.target_node, pair.reader_node
        )
    });
    println!(
        "case={label} trial={trial}{nodes} request={:?} result={:?} placement_query={} observed_node={observed} first_touch_ms={:.3} read_scan_mib_s={:.1}",
        result.request,
        result.result,
        result.placement_query,
        result.first_touch.as_secs_f64() * 1000.0,
        result.read_bandwidth_mib_per_second,
    );
}
