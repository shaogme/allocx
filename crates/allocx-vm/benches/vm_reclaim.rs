use core::{alloc::Layout, mem::MaybeUninit};
use std::{
    env,
    hint::black_box,
    process::exit,
    time::{Duration, Instant},
    vec,
};

use allocx_core::AllocRequest;
use allocx_source::ExtentSource;
use allocx_vm::{PageState, ReclaimReport, VmError, VmMode, VmOptions, VmPlan, VmSource};

const MIB: usize = 1024 * 1024;

struct Options {
    reservation_bytes: usize,
    extent_bytes: usize,
    reclaim_bytes: usize,
    trials: usize,
    mode: VmMode,
    batch: usize,
    columns: bool,
}

struct TrialResult {
    reserve: Duration,
    metadata_bytes: usize,
    reactivate: Duration,
    second_touch: Duration,
    activation: Duration,
    first_touch: Duration,
    release: Duration,
    decommit: Duration,
    close: Duration,
    page_size: usize,
    committed_after_acquire: Option<usize>,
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
    let mut mode = VmMode::Flat;
    let mut batch = 256;
    let mut columns = false;
    for argument in env::args().skip(1) {
        if argument == "--bench" {
            continue;
        }
        let Some((key, value)) = argument.split_once('=') else {
            return Err(
                "expected --reservation-mib=N, --extent-mib=N, --reclaim-mib=N, --trials=N, --mode=flat|bitmap|runs|runs2, or --batch-pages=N",
            );
        };
        if key == "--mode" {
            columns = value == "runs2";
            mode = match value {
                "flat" => VmMode::Flat,
                "bitmap" => VmMode::Bitmap,
                "runs" | "runs2" => VmMode::Runs,
                _ => return Err("expected --mode=flat|bitmap|runs|runs2"),
            };
            continue;
        }
        let parsed = value
            .parse::<usize>()
            .map_err(|_| "benchmark option must be an integer")?;
        match key {
            "--reservation-mib" => reservation_mib = parsed,
            "--extent-mib" => extent_mib = parsed,
            "--reclaim-mib" => reclaim_mib = parsed,
            "--trials" => trials = parsed,
            "--batch-pages" => batch = parsed,
            _ => {
                return Err(
                    "expected --reservation-mib=N, --extent-mib=N, --reclaim-mib=N, --trials=N, --mode=flat|bitmap|runs|runs2, or --batch-pages=N",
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
        mode,
        batch,
        columns,
        reservation_bytes,
        extent_bytes,
        reclaim_bytes,
        trials,
    })
}

fn run_trial(options: &Options) -> Result<TrialResult, String> {
    let settings = VmOptions {
        max_batch_pages: options.batch,
        ..VmOptions::default()
    };
    let plan = if options.columns {
        VmPlan::try_aligned(options.reservation_bytes, settings, &[MIB, 2 * MIB])
    } else {
        VmPlan::try_new(options.reservation_bytes, options.mode, settings)
    }
    .map_err(|e| e.to_string())?;
    let layout = plan.metadata_layout();
    let metadata_bytes = layout.size();
    let mut flat = vec![
        PageState::ReservedFree;
        if options.mode == VmMode::Flat {
            plan.page_count()
        } else {
            0
        }
    ];
    let mut raw = vec![
        MaybeUninit::uninit();
        if options.mode == VmMode::Flat {
            0
        } else {
            layout.size() + layout.align()
        }
    ];
    let reserve_start = Instant::now();
    let mut source = if options.mode == VmMode::Flat {
        VmSource::try_with_options(options.reservation_bytes, &mut flat, settings)
    } else {
        let offset = raw.as_ptr().align_offset(layout.align());
        VmSource::try_indexed_in(plan, &mut raw[offset..offset + layout.size()])
    }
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
    let committed_after_acquire = source.committed_bytes();

    let touch_start = Instant::now();
    let base = extent.base().as_ptr();
    for offset in (0..extent.len()).step_by(page_size) {
        // SAFETY: Every offset addresses a byte inside the active, page-aligned extent.
        unsafe { base.add(offset).write_volatile(black_box(1)) };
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

    let (reactivate, second_touch) = if decommit_error.is_none() {
        let start = Instant::now();
        let lease = source
            .try_acquire(request)
            .map_err(|error| format!("reactivation failed: {error}"))?;
        let reactivate = start.elapsed();
        let start = Instant::now();
        for offset in (0..lease.len()).step_by(page_size) {
            // SAFETY: This is a fresh, fully reactivated lease.
            unsafe {
                lease
                    .base()
                    .as_ptr()
                    .add(offset)
                    .write_volatile(black_box(2))
            };
        }
        let touch = start.elapsed();
        // SAFETY: Nothing was derived from this whole lease.
        unsafe { source.release_extent(lease) };
        (reactivate, touch)
    } else {
        (Duration::ZERO, Duration::ZERO)
    };
    #[cfg(feature = "diagnostics")]
    println!(
        "backend={:?} index={:?} longest_free_pages={:?}",
        source.activity(),
        source.index_stats(),
        source.longest_run_pages(page_size)
    );
    let close_start = Instant::now();
    source
        .try_close()
        .map_err(|error| format!("reservation close failed: {}", error))?;
    let close = close_start.elapsed();
    Ok(TrialResult {
        metadata_bytes,
        reactivate,
        second_touch,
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
        "trial={trial} mode={:?} columns={} batch={} metadata_bytes={} backend_calls={} reactivate_ns={} second_touch_ns={} reservation_bytes={} extent_bytes={} reclaim_target_bytes={} page_size={} reserve_ms={:.3} activation_ms={:.3} first_touch_ms={:.3} release_extent_ns={} decommit_ms={:.3} decommit_error={:?} decommitted_bytes={} committed_after_acquire={:?} committed_remaining={:?} close_ms={:.3}",
        options.mode,
        options.columns,
        options.batch,
        result.metadata_bytes,
        result.reclaim.backend_calls(),
        result.reactivate.as_nanos(),
        result.second_touch.as_nanos(),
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
        result.reclaim.committed_bytes_remaining(),
        as_millis(result.close),
    );
}

fn as_millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}
