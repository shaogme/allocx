//! Separate build and process. Capture per-instance counters after all joins;
//! a quiet Inspect or a LockView is not itself a business lock acquisition.

use std::io::{Error, Result};

use super::{Job, Load};
use allocx_bench::{Observation, Output};
use allocx_core::{
    Inspect, InspectOutput,
    diagnostics::{DiagnosticRequest, MetricDef, Reading, Reason, Unit, Window},
};
use allocx_sync::{lock_diag, spin_diag};

fn expected(job: &Job<'_>, def: &MetricDef) -> Option<u64> {
    let units = job.work.expected.units_per_iter;
    if *def == lock_diag::LOCK || *def == spin_diag::LOCK {
        Some(match job.load {
            Load::Short | Load::Long => units,
            Load::Pair => units * 2,
            Load::Grow => units * 3,
            Load::Free => 0,
            // A single outer coordinator guard; excluded from try attempts.
            Load::Held => 1,
        })
    } else if *def == lock_diag::TRY {
        Some(match job.load {
            Load::Free => job.work.items,
            Load::Held => units,
            _ => 0,
        })
    } else if *def == lock_diag::FAILED {
        Some(if job.load == Load::Held { units } else { 0 })
    } else {
        None
    }
}

pub(super) struct Events;

impl Events {
    pub(super) fn capture(
        job: &Job<'_>,
        source: &impl Inspect,
        index: usize,
        mut out: Option<&mut Output>,
    ) -> Result<()> {
        let defs: &[MetricDef] = if job.backend == "spin" {
            &[spin_diag::LOCK, spin_diag::CONTENDED, spin_diag::HINTS]
        } else {
            &[
                lock_diag::LOCK,
                lock_diag::CONTENDED,
                lock_diag::TRY,
                lock_diag::FAILED,
                lock_diag::ENQUEUE,
                lock_diag::PARK,
                lock_diag::WAKE,
                lock_diag::GATE,
                lock_diag::SPIN,
            ]
        };
        let mut nodes = [None; 2];
        let mut detail = [None; 9];
        let mut counters = [None; 2];
        let mut inspect = InspectOutput::with_diagnostics(
            &mut nodes,
            &mut counters,
            &mut detail,
            DiagnosticRequest::selected(defs),
        )
        .map_err(|_| Error::other("invalid lock event request"))?;
        inspect.capture(source);
        if inspect
            .diagnostic_report()
            .is_none_or(|r| r.truncated || r.written != defs.len())
        {
            return Err(Error::other("incomplete wrapper event capture"));
        }
        for def in defs {
            let event = inspect
                .diagnostics()
                .iter()
                .flatten()
                .find(|row| row.def == def && row.window == Window::Independent)
                .ok_or_else(|| Error::other("missing wrapper event"))?;
            let required = expected(job, def);
            // Never turn a known lower bound into an exact event count. Its
            // numeric value belongs to a different, explicitly named metric.
            let unit = match def.unit() {
                Unit::Calls => "calls",
                Unit::Events => "events",
                _ => return Err(Error::other("unexpected wrapper metric unit")),
            };
            let mut row = Observation {
                stage: "post-join",
                key: def.name(),
                index: index as u64,
                value: None,
                unit,
                quality: "exact",
                reason: "",
            };
            let bound;
            match event.value {
                Reading::Exact(n) if required.is_none_or(|k| k == n as u64) => {
                    row.value = Some(n as u128);
                }
                Reading::LowerBound(n) if required.is_none_or(|k| k >= n as u64) => {
                    bound = format!("{}.lower_bound", def.name());
                    row.key = &bound;
                    row.value = Some(n as u128);
                }
                Reading::Unavailable(Reason::NotApplicable)
                    if *def == lock_diag::GATE && matches!(job.backend, "mutex" | "alloc") =>
                {
                    row.reason = "no FIFO gate on this wrapper";
                }
                Reading::Saturated if required.is_none() => row.reason = "saturated counter",
                _ => {
                    return Err(Error::other(format!(
                        "{}: unexpected {} {:?}",
                        job.work.id,
                        def.name(),
                        event.value
                    )));
                }
            }
            if let Some(output) = out.as_deref_mut() {
                output.observation(&job.work, job.backend, row)?;
            }
        }
        Ok(())
    }
}
