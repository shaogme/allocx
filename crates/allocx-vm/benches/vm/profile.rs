//! Retention and instrumented batch counters replay the same whole-lease lifecycle.

use std::io::{Error, Result};

use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload};
use allocx_source::ExtentSource;
use allocx_vm::{PageState, PurgeLimits, VmMode, VmOptions, VmPlan, VmSource};

use super::fixture::{Host, Input, Metrics, Table};

fn snapshot(
    sink: &mut Option<Metrics<'_>>,
    vm: &VmSource<'_>,
    stage: &str,
    discarded: usize,
) -> Result<()> {
    let Some(metrics) = sink else { return Ok(()) };
    metrics.write(stage, "discard-accepted-total", discarded, "bytes")?;
    metrics.unavailable(
        stage,
        "rss",
        "bytes",
        "no resident-set sampling; accepted discard is not RSS",
    )?;
    #[cfg(not(feature = "diagnostics"))]
    {
        metrics.write(
            stage,
            "reserved",
            vm.confirmed_reserved_bytes().expect("owned"),
            "bytes",
        )?;
        metrics.write(
            stage,
            "active",
            vm.committed_bytes().expect("known"),
            "bytes",
        )?;
        metrics.write(stage, "leases", vm.active_leases(), "leases")?;
        metrics.write(stage, "leased", vm.leased_pages(), "pages")?;
        metrics.write(stage, "committed-free", vm.committed_free_pages(), "pages")?;
        metrics.write(stage, "quarantined", vm.quarantined_pages(), "pages")?;
    }
    #[cfg(feature = "diagnostics")]
    {
        let activity = vm.activity();
        Host::check(activity.saturated, false)?;
        metrics.write(stage, "commits", activity.commits, "calls")?;
        metrics.write(stage, "decommits", activity.decommits, "calls")?;
        metrics.write(stage, "width-1", activity.widths[0], "calls")?;
        metrics.write(stage, "width-2-16", activity.widths[1], "calls")?;
        metrics.write(stage, "peak-free", activity.peak_free, "pages")?;
        metrics.write(stage, "failures", activity.failures, "calls")?;
    }
    Ok(())
}

fn replay(input: &Input, plan: VmPlan, mut sink: Option<Metrics<'_>>) -> Result<usize> {
    let n = input.pages;
    let p = input.page;
    let batch = plan.options().max_batch_pages();
    let mut table = Table::new(plan);
    let mut vm = table.open();
    if let Some(row) = &mut sink {
        row.write(
            "geometry",
            "metadata",
            plan.metadata_layout().size(),
            "bytes",
        )?;
        row.write("geometry", "page-size", p, "bytes")?;
        row.write("geometry", "batch-limit", batch, "pages")?;
    }
    snapshot(&mut sink, &vm, "reserved", 0)?;
    let request_main = Host::request((n - 1) * p, p);
    let main = vm.try_acquire(request_main).expect("active front");
    let guard = vm.try_acquire(Host::request(p, p)).expect("live tail");
    let mark = input.seed as u8;
    Host::check(vm.committed_bytes(), Some(n * p))?;
    snapshot(&mut sink, &vm, "committed", 0)?;
    Host::touch(&guard, p, !mark);
    Host::touch(&main, p, mark);
    Host::check(Host::check_touch(&main, p, mark), n - 1)?;
    snapshot(&mut sink, &vm, "touched", 0)?;
    Host::release(&mut vm, main);
    Host::check(vm.leased_pages(), 1)?;
    Host::check(vm.committed_free_pages(), n - 1)?;
    Host::check(vm.committed_bytes(), Some(n * p))?;
    snapshot(&mut sink, &vm, "returned", 0)?;

    let half = n / 2;
    let report = vm.try_decommit_free(half * p - 1).map_err(Error::other)?;
    let mut total = report.bytes_decommitted();
    Host::check(total, half * p)?;
    Host::check(report.backend_calls(), half.div_ceil(batch))?;
    Host::check(report.committed_bytes_remaining(), Some((n - half) * p))?;
    for (i, observed) in vm.page_states().iter().enumerate() {
        let state = if i < half {
            PageState::ReservedFree
        } else if i == n - 1 {
            PageState::Leased
        } else {
            PageState::CommittedFree
        };
        Host::check(observed, state)?;
    }
    snapshot(&mut sink, &vm, "half-discard", total)?;
    let again = vm
        .try_acquire(request_main)
        .expect("reactivate mixed R/C extent");
    Host::check(vm.committed_bytes(), Some(n * p))?;
    snapshot(&mut sink, &vm, "reactivated", total)?;
    Host::touch(&again, p, mark.wrapping_add(1));
    Host::check(Host::check_touch(&again, p, mark.wrapping_add(1)), n - 1)?;
    snapshot(&mut sink, &vm, "retouched", total)?;
    Host::release(&mut vm, again);

    let limits = PurgeLimits {
        max_pages: batch,
        max_calls: 1,
        max_checks: n,
    };
    let mut remaining = n - 1;
    while remaining != 0 {
        let progress = vm.try_purge_step(limits).map_err(Error::other)?;
        Host::check(progress.calls, 1)?;
        Host::check(progress.completed_pages, remaining.min(batch))?;
        remaining -= progress.completed_pages;
        total += progress.completed_pages * p;
    }
    Host::check(vm.committed_bytes(), Some(p))?;
    Host::check(Host::check_touch(&guard, p, !mark), 1)?;
    snapshot(&mut sink, &vm, "purged-with-guard", total)?;
    Host::release(&mut vm, guard);
    let final_page = vm.try_decommit_free(p).map_err(Error::other)?;
    total += final_page.bytes_decommitted();
    Host::check(vm.committed_bytes(), Some(0))?;
    Host::check(vm.active_leases(), 0)?;
    #[cfg(feature = "diagnostics")]
    {
        let calls = (n - 1).div_ceil(batch) + 1 + half.div_ceil(batch);
        let activity = vm.activity();
        Host::check(activity.commits, calls)?;
        Host::check(activity.decommits, calls)?;
        Host::check(activity.widths.iter().sum::<usize>(), calls * 2)?;
        Host::check(activity.failures, 0)?;
    }
    snapshot(&mut sink, &vm, "discarded", total)?;
    vm.try_close().map_err(Error::other)?;
    Host::check(vm.confirmed_reserved_bytes(), Some(0))?;
    snapshot(&mut sink, &vm, "closed", total)?;
    Ok(total)
}

pub(super) struct Profile;

impl Profile {
    pub(super) fn sample(config: &BenchConfig, out: &mut Output, input: &Input) -> Result<()> {
        let (id, lane) = if cfg!(feature = "diagnostics") {
            ("vm.activity.v1", Stage::Structure)
        } else {
            ("vm.retention.v1", Stage::Space)
        };
        let stage = config.inputs().stage;
        let n = input.pages;
        let work = Workload {
            id,
            lane,
            seed: input.seed,
            items: n as u64,
            unit: "lifecycle",
            setup: "N-1 pages + guard; touch, release, half discard, retouch, bounded purge (one call per step) to guard, then close",
            allocator: "flat-bitmap-runs; batch 1/16",
            trace_digest: ((n as u64) << 32) | ((input.page as u64) << 8) | (input.seed & 255),
            expected: Datum {
                units_per_iter: 6,
                digest: (6 * (n + n / 2) * input.page) as u64,
            },
            comparison: Comparison::Absolute,
        };
        if stage == Stage::Plan {
            return out.plan(config, &work);
        }
        if stage != Stage::Verify && stage != lane {
            return Ok(());
        }
        let mut observed = Datum {
            units_per_iter: 0,
            digest: 0,
        };
        for mode in [VmMode::Flat, VmMode::Bitmap, VmMode::Runs] {
            for batch in [1, 16] {
                let options = VmOptions::default().with_max_batch_pages(batch);
                let plan = VmPlan::try_new(n * input.page, mode, options).map_err(Error::other)?;
                let name = format!("{mode:?}-batch{batch}");
                let sink = (stage == lane).then(|| Metrics::new(out, &work, &name));
                let accepted = replay(input, plan, sink)?;
                Host::check(accepted, (n + n / 2) * input.page)?;
                observed.digest += accepted as u64;
                observed.units_per_iter += 1;
            }
        }
        if stage == Stage::Verify {
            out.check(&work, observed)?;
        }
        Ok(())
    }
}
