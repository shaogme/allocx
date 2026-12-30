use core::ops::Range;

use super::VmSource;
use crate::{
    MappingState, PageState,
    hosted::protocol::{
        MaintenanceError, MaintenanceReport, PurgeLimits, PurgePolicy, ReclaimError, ReclaimReport,
        StepStop, VmError, VmOperation,
    },
};
use allocx_core::{BudgetPort, Vm};

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Mode {
    Purge,
    Repair,
}

/// A temporary exclusive view; it neither owns nor duplicates VM metadata.
pub(super) struct Maintenance<'source, 'meta, P: BudgetPort<Vm>> {
    source: &'source mut VmSource<'meta, P>,
}

impl<'source, 'meta, P: BudgetPort<Vm>> Maintenance<'source, 'meta, P> {
    pub(super) fn new(source: &'source mut VmSource<'meta, P>) -> Self {
        Self { source }
    }

    // A repair can never mint a new reservation or authorize an operation on L.
    fn transition(
        &mut self,
        span: Range<usize>,
        completed: usize,
        mode: Mode,
    ) -> Result<(), usize> {
        let repair = mode == Mode::Repair;
        let operation = if repair {
            VmOperation::Repair
        } else {
            VmOperation::Decommit
        };
        let outcome = self.source.batch(operation, span.clone());
        let (prefix, unknown) = match outcome {
            Ok(()) => (span.len(), 0),
            Err(parts) => parts,
        };
        let cut = span.start + prefix;
        if prefix != 0 {
            if repair {
                self.source
                    .pages
                    .set(span.start..cut, PageState::CommittedFree);
                self.source.counts.uncertain -= prefix;
                self.source.counts.free += prefix;
            } else {
                self.source
                    .pages
                    .set(span.start..cut, PageState::ReservedFree);
                self.source.counts.free -= prefix;
            }
        }
        if !repair && unknown != 0 {
            self.source
                .pages
                .set(cut..cut + unknown, PageState::Quarantined);
            self.source.counts.free -= unknown;
            self.source.counts.uncertain += unknown;
        }
        if repair {
            self.source.mapping.repaired(prefix * self.source.page_size);
        } else {
            self.source.mapping.discarded(
                prefix * self.source.page_size,
                unknown * self.source.page_size,
            );
        }
        self.source.update_due();
        if outcome.is_err() {
            self.source
                .record_failure(operation, span, completed + prefix, unknown);
            return Err(prefix);
        }
        Ok(())
    }

    pub(super) fn decommit_free(
        &mut self,
        target_bytes: usize,
    ) -> Result<ReclaimReport, ReclaimError> {
        let mut done = 0;
        let mut calls = 0;
        let mut next = 0;
        let target = target_bytes
            .div_ceil(self.source.page_size)
            .min(self.source.counts.free);
        if self.source.mapping_state() == MappingState::OwnershipLost {
            return Err(ReclaimError::new(
                ReclaimReport::lost(self.source.commit_bounds()),
                VmError::OwnershipLost,
            ));
        }
        if !self.source.mapping.live() {
            return Err(ReclaimError::new(
                ReclaimReport::new(0, self.source.commit_bounds(), 0),
                VmError::Unavailable,
            ));
        }
        while done < target {
            let Some(start) = self.source.pages.next(next, PageState::CommittedFree) else {
                break;
            };
            let limit = (target - done)
                .min(self.source.options.max_batch_pages())
                .min(self.source.pages.len() - start);
            next = self
                .source
                .pages
                .run_end(start..start + limit, PageState::CommittedFree);
            calls += 1;
            if let Err(prefix) = self.transition(start..next, done, Mode::Purge) {
                let report = ReclaimReport::new(
                    (done + prefix) * self.source.page_size,
                    self.source.commit_bounds(),
                    calls,
                );
                return Err(
                    ReclaimError::new(report, VmError::Backend(VmOperation::Decommit))
                        .with_quarantine(
                            self.source
                                .last_failure
                                .map_or(0, |r| r.uncertain_pages * self.source.page_size),
                        ),
                );
            }
            done += next - start;
        }
        Ok(ReclaimReport::new(
            done * self.source.page_size,
            self.source.commit_bounds(),
            calls,
        ))
    }

    pub(super) fn step(
        &mut self,
        range: Range<usize>,
        limits: PurgeLimits,
        mode: Mode,
    ) -> Result<MaintenanceReport, MaintenanceError> {
        let repair = mode == Mode::Repair;
        let mut report = MaintenanceReport {
            stop: StepStop::NoEligible,
            checked_units: 0,
            calls: 0,
            completed_pages: 0,
            next_page: if repair {
                range.start
            } else {
                self.source.cursor
            },
            committed_free_pages: self.source.committed_free_pages(),
            quarantined_pages: self.source.quarantined_pages(),
        };
        if !self.source.mapping.live()
            || range.end > self.source.pages.len()
            || range.start > range.end
        {
            report.stop = StepStop::Unavailable;
            let error = if self.source.mapping.live() {
                VmError::InvalidOptions
            } else {
                VmError::Unavailable
            };
            return Err(MaintenanceError::new(error, report));
        }
        let mut target = limits.max_pages;
        if !repair && let PurgePolicy::Watermarks { low, .. } = self.source.options.purge() {
            if !self.source.due {
                report.stop = StepStop::NotDue;
                return Ok(report);
            }
            target = target.min(self.source.counts.free - low);
        }
        let wanted = if repair {
            PageState::Quarantined
        } else {
            PageState::CommittedFree
        };
        let mut left = range.len();
        while left != 0 {
            if report.completed_pages == target
                || report.calls == limits.max_calls
                || report.checked_units == limits.max_checks
            {
                report.stop = StepStop::BudgetExhausted;
                break;
            }
            if (repair && self.source.counts.uncertain == 0)
                || (!repair && self.source.counts.free == 0)
            {
                break;
            }
            let mut pos = report.next_page;
            let end = pos + left.min(range.end - pos);
            let first = pos;
            let unit_end = |page: usize| {
                if self.source.indexed {
                    end.min((page | 63) + 1)
                } else {
                    page + 1
                }
            };
            let mut start = None;
            while pos < end && report.checked_units < limits.max_checks {
                let stop = unit_end(pos);
                report.checked_units += 1;
                if let Some(found) = self.source.pages.next_in(pos..stop, wanted) {
                    start = Some(found);
                    break;
                }
                pos = stop;
            }
            if let Some(found) = start {
                let limit = found
                    + (target - report.completed_pages)
                        .min(self.source.options.max_batch_pages())
                        .min(end - found);
                pos = found;
                loop {
                    // The first leaf was charged when looking for a candidate.
                    let stop = unit_end(pos).min(limit);
                    pos = self.source.pages.run_end(pos..stop, wanted);
                    if pos != stop || pos == limit || report.checked_units == limits.max_checks {
                        break;
                    }
                    report.checked_units += 1;
                }
            }
            left -= pos - first;
            report.next_page = if !repair && pos == range.end { 0 } else { pos };
            if !repair {
                self.source.cursor = report.next_page
            }
            let Some(start) = start else { continue };
            report.calls += 1;
            let result = self.transition(start..pos, report.completed_pages, mode);
            report.committed_free_pages = self.source.counts.free;
            report.quarantined_pages = self.source.counts.uncertain;
            if let Err(prefix) = result {
                report.completed_pages += prefix;
                report.stop = StepStop::BackendFailure;
                let op = if repair {
                    VmOperation::Repair
                } else {
                    VmOperation::Decommit
                };
                return Err(MaintenanceError::new(VmError::Backend(op), report));
            }
            report.completed_pages += pos - start;
        }
        if report.completed_pages == target && target > 0 {
            report.stop = if !repair
                && matches!(self.source.options.purge(),PurgePolicy::Watermarks{low,..} if low==self.source.counts.free)
            {
                StepStop::BelowLow
            } else {
                StepStop::TargetMet
            };
        }
        Ok(report)
    }
}
