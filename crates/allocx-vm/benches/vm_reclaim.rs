use core::alloc::Layout;
use std::{
    env,
    hint::black_box,
    process::exit,
    time::{Duration, Instant},
    vec,
};

use allocx_core::AllocRequest;
use allocx_source::ExtentSource;
use allocx_vm::{PageState, ReclaimReport, VmError, VmSource};

const PAGE_METADATA_BYTES: usize = 4096;
const MIB: usize = 1024 * 1024;

struct Options {
    reservation_bytes: usize,
    extent_bytes: usize,
    reclaim_bytes: usize,
    trials: usize,
}

struct TrialResult {
    reserve: Duration,
    activation: Duration,
    first_touch: Duration,
    release: Duration,
    decommit: Duration,
    close: Duration,
    page_size: usize,
    committed_after_acquire: usize,
    reclaim: ReclaimReport,
    decommit_error: Option<VmError>,
}

fn main() {
    let options = match parse_options() {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}");
            exit(2);
        }
    };
    for trial in 1..=options.trials {
        match run_trial(&options) {
            Ok(result) => print_result(trial, &options, result),
            Err(error) => {
                eprintln!("VM reclaim benchmark failed: {error}");
                exit(1);
            }
        }
    }
}

fn parse_options() -> Result<Options, &'static str> {
    let mut reservation_mib = 64usize;
    let mut extent_mib = 16usize;
    let mut reclaim_mib = 16usize;
    let mut trials = 5usize;
    for argument in env::args().skip(1) {
        if argument == "--bench" {
            continue;
        }
        let Some((key, value)) = argument.split_once('=') else {
            return Err(
                "expected --reservation-mib=N, --extent-mib=N, --reclaim-mib=N, or --trials=N",
            );
        };
        let parsed = value
            .parse::<usize>()
            .map_err(|_| "benchmark option must be an integer")?;
        match key {
            "--reservation-mib" => reservation_mib = parsed,
            "--extent-mib" => extent_mib = parsed,
            "--reclaim-mib" => reclaim_mib = parsed,
            "--trials" => trials = parsed,
            _ => {
                return Err(
                    "expected --reservation-mib=N, --extent-mib=N, --reclaim-mib=N, or --trials=N",
                );
            }
        }
    }
    if reservation_mib == 0 || extent_mib == 0 || reclaim_mib == 0 || trials == 0 {
        return Err("reservation, extent, reclaim, and trial counts must be positive");
    }
    let reservation_bytes = reservation_mib
        .checked_mul(MIB)
        .ok_or("reservation size overflows usize")?;
    let extent_bytes = extent_mib
        .checked_mul(MIB)
        .ok_or("extent size overflows usize")?;
    let reclaim_bytes = reclaim_mib
        .checked_mul(MIB)
        .ok_or("reclaim size overflows usize")?;
    if extent_bytes > reservation_bytes || reclaim_bytes > extent_bytes {
        return Err("extent must fit in the reservation and reclaim must fit in the extent");
    }
    Ok(Options {
        reservation_bytes,
        extent_bytes,
        reclaim_bytes,
        trials,
    })
}

fn run_trial(options: &Options) -> Result<TrialResult, String> {
    let metadata_entries = options.reservation_bytes / PAGE_METADATA_BYTES + 1;
    let mut metadata = vec![PageState::ReservedFree; metadata_entries];
    let reserve_start = Instant::now();
    let mut source = VmSource::try_new(options.reservation_bytes, &mut metadata)
        .map_err(|error| format!("reservation failed: {}", error.error()))?;
    let reserve = reserve_start.elapsed();
    let page_size = source.page_size();
    let layout = Layout::from_size_align(options.extent_bytes, page_size)
        .map_err(|_| String::from("extent layout is invalid for this page size"))?;
    let request = AllocRequest::try_new(layout)
        .map_err(|_| String::from("extent allocation request is invalid"))?;

    let activation_start = Instant::now();
    let extent = source
        .try_acquire(request)
        .map_err(|error| format!("extent activation failed: {error}"))?;
    let activation = activation_start.elapsed();
    let committed_after_acquire = source
        .committed_bytes()
        .ok_or_else(|| String::from("unexpected quarantine after fresh acquisition"))?;

    let touch_start = Instant::now();
    let base = extent.base().as_ptr();
    for offset in (0..extent.len()).step_by(page_size) {
        // SAFETY: Every offset addresses a byte inside the active, page-aligned extent.
        unsafe { base.add(offset).write(black_box(1)) };
    }
    let first_touch = touch_start.elapsed();

    let release_start = Instant::now();
    // SAFETY: This is the unique live extent returned by this source and no block was derived.
    unsafe { source.release_extent(extent) };
    let release = release_start.elapsed();

    let decommit_start = Instant::now();
    let (reclaim, decommit_error) = match source.try_decommit_free(options.reclaim_bytes) {
        Ok(report) => (report, None),
        Err(error) => (error.completed(), Some(error.error())),
    };
    let decommit = decommit_start.elapsed();

    let close_start = Instant::now();
    source
        .try_close()
        .map_err(|error| format!("reservation close failed: {}", error.error()))?;
    let close = close_start.elapsed();
    Ok(TrialResult {
        reserve,
        activation,
        first_touch,
        release,
        decommit,
        close,
        page_size,
        committed_after_acquire,
        reclaim,
        decommit_error,
    })
}

fn print_result(trial: usize, options: &Options, result: TrialResult) {
    println!(
        "trial={trial} reservation_bytes={} extent_bytes={} reclaim_target_bytes={} page_size={} reserve_ms={:.3} activation_ms={:.3} first_touch_ms={:.3} release_extent_ns={} decommit_ms={:.3} decommit_error={:?} decommitted_bytes={} committed_after_acquire={} committed_remaining={} close_ms={:.3} committed_upper={} quarantined={}",
        options.reservation_bytes,
        options.extent_bytes,
        options.reclaim_bytes,
        result.page_size,
        as_millis(result.reserve),
        as_millis(result.activation),
        as_millis(result.first_touch),
        result.release.as_nanos(),
        as_millis(result.decommit),
        result.decommit_error,
        result.reclaim.bytes_decommitted(),
        result.committed_after_acquire,
        result
            .reclaim
            .committed_bytes_remaining()
            .map_or_else(|| String::from("unknown"), |size| size.to_string()),
        as_millis(result.close),
        result.reclaim.commit_bounds().committed_upper_bytes(),
        result.reclaim.commit_bounds().quarantined_bytes(),
    );
}

fn as_millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}
