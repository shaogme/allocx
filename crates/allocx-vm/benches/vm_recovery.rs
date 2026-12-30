//! Linux-only opt-in refusal injection. One locked page makes a later
//! MADV_DONTNEED batch fail without altering any mapping or private VM state.

#[path = "vm/fixture.rs"]
mod fixture;

use std::io::{Error, Result};

use allocx_bench::{BenchConfig, Comparison, Datum, Failure, Output, Stage, Workload};
use allocx_source::{Extent, ExtentSource, SourceError};
use allocx_vm::{PageState, PurgeLimits, VmError, VmMode, VmOperation, VmOptions, VmPlan};

use fixture::{Host, Input, Metrics, Table};

#[cfg(all(
    target_os = "linux",
    not(target_vendor = "unikraft"),
    not(target_family = "wasm"),
    any(target_env = "gnu", target_env = "musl")
))]
use {
    allocx_bench::{lock_pages, unlock_pages},
    core::num::NonZeroUsize,
};

#[cfg(all(
    target_os = "linux",
    not(target_vendor = "unikraft"),
    not(target_family = "wasm"),
    any(target_env = "gnu", target_env = "musl")
))]
fn lock_page(lease: &Extent, page: usize, lock: bool) -> Result<()> {
    let page = NonZeroUsize::new(page).ok_or_else(|| Error::other("empty lock target"))?;
    if lease.len() / page < 3 {
        return Err(Error::other("missing lock target"));
    }
    // SAFETY: The third complete page lies within this fixture's live
    // mapping. Unlock uses a newly acquired lease, not the released address.
    let result = unsafe {
        let addr = lease.base().add(2 * page.get());
        if lock {
            lock_pages(addr, page)
        } else {
            unlock_pages(addr, page)
        }
    };
    result.map_err(|reason| {
        Error::other(format!("mlock/munlock requires one allowed page: {reason}"))
    })
}

#[cfg(not(all(
    target_os = "linux",
    not(target_vendor = "unikraft"),
    not(target_family = "wasm"),
    any(target_env = "gnu", target_env = "musl")
)))]
fn lock_page(_: &Extent, _: usize, _: bool) -> Result<()> {
    Err(Error::other(
        "Linux GNU/musl MADV_DONTNEED on a locked page required",
    ))
}

fn exercise(input: &Input, mut sink: Option<Metrics<'_>>) -> Result<Failure<'static>> {
    let p = input.page;
    let n = input.pages;
    let options = VmOptions::default().with_max_batch_pages(2);
    let plan = VmPlan::try_new(n * p, VmMode::Runs, options).map_err(Error::other)?;
    let mut table = Table::new(plan);
    let mut vm = table.open();
    let req = Host::request((n - 1) * p, p);
    let target = vm.try_acquire(req).map_err(Error::other)?;
    let guard = vm.try_acquire(Host::request(p, p)).map_err(Error::other)?;
    let mark = input.seed as u8;
    Host::touch(&guard, p, mark);
    if let Err(error) = lock_page(&target, p, true) {
        Host::release(&mut vm, target);
        Host::release(&mut vm, guard);
        vm.try_close().map_err(Error::other)?;
        return Err(error);
    }
    Host::release(&mut vm, target);

    let live_before = vm.leased_pages() * p;
    let error = vm
        .try_decommit_free(n * p)
        .expect_err("locked second batch");
    let live_after = vm.leased_pages() * p;
    let prefix = error.completed();
    Host::check(error.error(), VmError::Backend(VmOperation::Decommit))?;
    Host::check(live_before, p)?;
    Host::check(live_after, p)?;
    Host::check(prefix.backend_calls(), 2)?;
    Host::check(prefix.bytes_decommitted(), 2 * p)?;
    Host::check(prefix.committed_bytes_remaining(), None)?;
    Host::check(error.quarantined_bytes(), 2 * p)?;
    let failed = vm
        .last_failure()
        .ok_or_else(|| Error::other("missing evidence"))?;
    Host::check(failed.operation, VmOperation::Decommit)?;
    Host::check(failed.start, 2)?;
    Host::check(failed.attempted_pages, 2)?;
    Host::check(failed.completed_pages, 2)?;
    Host::check(failed.uncertain_pages, 2)?;
    Host::check(vm.commit_bounds(), failed.bounds)?;
    Host::check(failed.bounds.known_active_bytes(), (n - 4) * p)?;
    Host::check(failed.bounds.committed_upper_bytes(), (n - 2) * p)?;
    Host::check(vm.leased_pages(), 1)?;
    Host::check(vm.active_leases(), 1)?;
    for (i, state) in vm.page_states().iter().enumerate() {
        let expected = match i {
            0..=1 => PageState::ReservedFree,
            2..=3 => PageState::Quarantined,
            i if i == n - 1 => PageState::Leased,
            _ => PageState::CommittedFree,
        };
        Host::check(state, expected)?;
    }
    // One successful prefix, one uncertain batch. Neither the untouched
    // free suffix nor the live guard may be misreported as isolated.
    let repair_needed = SourceError::Backend {
        domain: VmOperation::backend_domain(),
        code: VmOperation::Repair.source_error_code(),
    };
    Host::check(vm.try_acquire(req).err(), Some(repair_needed))?;
    Host::check(vm.quarantined_pages(), 2)?;
    Host::check(vm.active_leases(), 1)?;
    if let Some(row) = &mut sink {
        row.write(
            "refused",
            "accepted-prefix",
            prefix.bytes_decommitted(),
            "bytes",
        )?;
        row.write(
            "refused",
            "active-lower",
            failed.bounds.known_active_bytes(),
            "bytes",
        )?;
        row.write(
            "refused",
            "active-upper",
            failed.bounds.committed_upper_bytes(),
            "bytes",
        )?;
        row.unavailable(
            "refused",
            "active",
            "bytes",
            "uncertain batch; see lower and upper bounds",
        )?;
        row.unavailable("refused", "rss", "bytes", "no resident-set sampling")?;
        row.write("refused", "quarantined", vm.quarantined_pages(), "pages")?;
        row.write("refused", "discard-calls", prefix.backend_calls(), "calls")?;
    }

    let limits = PurgeLimits {
        max_pages: 1,
        max_calls: 1,
        max_checks: n,
    };
    for i in 2..4 {
        let restored = vm.try_repair(i..4, limits).map_err(Error::other)?;
        Host::check(restored.completed_pages, 1)?;
        Host::check(restored.calls, 1)?;
        Host::check(restored.quarantined_pages, 3 - i)?;
        Host::check(vm.page_states().get(i), Some(PageState::CommittedFree))?;
        if i == 2 {
            Host::check(vm.try_acquire(req).err(), Some(repair_needed))?;
        }
    }
    Host::check(vm.committed_bytes(), Some((n - 2) * p))?;
    let renewed = vm.try_acquire(req).map_err(Error::other)?;
    lock_page(&renewed, p, false)?;
    Host::touch(&renewed, p, !mark);
    Host::check(Host::check_touch(&renewed, p, !mark), n - 1)?;
    Host::release(&mut vm, renewed);
    let retry = vm.try_decommit_free(n * p).map_err(Error::other)?;
    Host::check(retry.bytes_decommitted(), (n - 1) * p)?;
    Host::check(retry.committed_bytes_remaining(), Some(p))?;
    Host::check(Host::check_touch(&guard, p, mark), 1)?;
    let activity = vm.activity();
    Host::check(activity.saturated, false)?;
    Host::check(activity.failures, 1)?;
    Host::check(activity.isolated, 2)?;
    Host::check(activity.repaired, 2)?;
    if let Some(row) = &mut sink {
        row.write("retry", "repairs", activity.repairs, "calls")?;
        row.write("retry", "repaired", activity.repaired, "pages")?;
        row.write("retry", "quarantined", vm.quarantined_pages(), "pages")?;
        row.write(
            "retry",
            "accepted-retry",
            retry.bytes_decommitted(),
            "bytes",
        )?;
        row.write("retry", "live", vm.leased_pages(), "pages")?;
    }
    Host::release(&mut vm, guard);
    vm.try_close().map_err(Error::other)?;
    Host::check(vm.confirmed_reserved_bytes(), Some(0))?;
    Ok(Failure {
        step: failed.start as u64,
        cause: "locked-page-discard",
        expected: true,
        completed: failed.completed_pages as u64,
        returned: 0,
        live_before: live_before as u64,
        live_after: live_after as u64,
        digest: (prefix.bytes_decommitted() + activity.repaired * p + retry.bytes_decommitted())
            as u64,
    })
}

fn suite(config: &BenchConfig, out: &mut Output, input: &Input) -> Result<()> {
    let stage = config.inputs().stage;
    let p = input.page as u64;
    let n = input.pages as u64;
    for lane in [Stage::Structure, Stage::Failure] {
        let work = Workload {
            id: "vm.isolation.v1",
            lane,
            seed: input.seed,
            items: n,
            unit: "recovery",
            setup: "lock one page of the second two-page batch; keep a live tail through failure, repair and retry",
            allocator: "runs-batch2-linux",
            trace_digest: n << 32 | p << 8 | input.seed & 255,
            expected: Datum {
                units_per_iter: 1,
                digest: (n + 3) * p,
            },
            comparison: Comparison::Absolute,
        };
        if stage == Stage::Plan {
            out.plan(config, &work)?;
        } else if stage == Stage::Verify || stage == lane {
            let observed = exercise(
                input,
                (stage == Stage::Structure).then(|| Metrics::new(out, &work, "runs")),
            )?;
            Host::check(observed.digest, work.expected.digest)?;
            if stage == Stage::Verify {
                out.check(
                    &work,
                    Datum {
                        units_per_iter: 1,
                        digest: observed.digest,
                    },
                )?;
            } else if stage == Stage::Failure {
                out.failure(&work, observed)?;
            }
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let identity = if cfg!(all(
        target_os = "linux",
        not(target_vendor = "unikraft"),
        not(target_family = "wasm"),
        any(target_env = "gnu", target_env = "musl")
    )) {
        "1,allocx-vm,vm_recovery,mlock,linux-mlock"
    } else {
        "1,allocx-vm,vm_recovery,mlock,unsupported"
    };
    Host::run(identity, suite)
}
