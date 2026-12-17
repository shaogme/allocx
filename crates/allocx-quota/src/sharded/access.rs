#[cfg(all(test, not(miri)))]
mod models;

use core::sync::atomic::Ordering::SeqCst;

use allocx_core::{AllocError, AllocGoal};
use allocx_observe::SnapshotError;

use crate::{
    gate::ShortGate,
    sharded::ledger::{Ledger, QuotaSnapshot},
};

#[cfg(not(all(test, not(miri))))]
use core::sync::atomic::AtomicUsize;

#[cfg(all(test, not(miri)))]
use loom::sync::atomic::AtomicUsize;

/// One coherent sample of the request, block and accessible-byte accounts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuotaAccessSnapshot {
    quota: QuotaSnapshot,
    live: usize,
    limit: Option<usize>,
}

/// Available E, never a speculative estimate of committed usage. Only the
/// gate may move credit; observer probes must nevertheless use atomic loads.
pub(crate) struct AccessBudget {
    gate: ShortGate,
    limit: usize,
    free: AtomicUsize,
}

/// Owns just the positive net changes. The old ticket remains fully charged
/// across the callback, independently of other threads or nested transactions.
pub(crate) struct AccessPending<'a, const N: usize> {
    access: &'a AccessBudget,
    ledger: &'a Ledger<N>,
    index: usize,
    goal: AllocGoal,
    held_request: usize,
    held_block: usize,
    held_access: usize,
    shrink_request: usize,
    covered_access: usize,
    active: bool,
}

impl QuotaAccessSnapshot {
    /// The ordinary request/block snapshot, including idle lane credit.
    pub const fn quota(self) -> QuotaSnapshot {
        self.quota
    }

    /// Sum of the entire granted prefix of every currently live ticket.
    pub const fn live_accessible_bytes(self) -> usize {
        self.live
    }

    /// None means every ticket is exact, not unlimited excess.
    pub const fn access_limit(self) -> Option<usize> {
        self.limit
    }

    pub(crate) fn sample(
        quota: QuotaSnapshot,
        account: Option<&AccessBudget>,
    ) -> Result<Self, SnapshotError> {
        let requested = quota.live_requested_bytes();
        let (limit, live) = if let Some(e) = account {
            let live = e
                .limit
                .checked_sub(e.free.load(SeqCst))
                .ok_or(SnapshotError::Corrupt)?;
            if requested > live || (quota.live_blocks() == 0 && live != 0) {
                return Err(SnapshotError::Corrupt);
            }
            (Some(e.limit), live)
        } else {
            (None, requested)
        };
        Ok(Self { quota, live, limit })
    }
}

impl AccessBudget {
    #[cfg(not(all(test, not(miri))))]
    pub(crate) const fn new(limit: usize) -> Self {
        Self {
            gate: ShortGate::new(),
            limit,
            free: AtomicUsize::new(limit),
        }
    }

    #[cfg(all(test, not(miri)))]
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            gate: ShortGate::new(),
            limit,
            free: AtomicUsize::new(limit),
        }
    }

    pub(crate) const fn limit(&self) -> usize {
        self.limit
    }

    /// Both the Q/K reservation and E debit happen under this gate. Returning
    /// AccessPending transfers ownership, not the gate, to the caller.
    pub(crate) fn admit<'a, const N: usize>(
        &'a self,
        ledger: &'a Ledger<N>,
        index: usize,
        before: (usize, usize),
        next: AllocGoal,
    ) -> Result<AccessPending<'a, N>, AllocError> {
        self.gate.enter(|| {
            ledger.check_admission()?;
            let (old_request, old_access) = before;
            let free = self.free.load(SeqCst);
            if free > self.limit || old_access > self.limit - free {
                return Err(ledger.fail());
            }
            let held_access = next.ceiling().saturating_sub(old_access).min(free);
            // Addition is bounded by next.ceiling(), including for Emax=usize::MAX.
            let ceiling = next.ceiling().min(old_access) + held_access;
            let goal = next
                .request()
                .with_ceiling(ceiling)
                .map_err(|_| AllocError::quota_exceeded())?;
            let after = next.request().layout().size();
            let held_request = after.saturating_sub(old_request);
            let held_block = usize::from(old_request == 0);
            if held_request != 0 || held_block != 0 {
                // Transfer Q into this transaction. Never drop a live standalone
                // Reservation outside the gate, or refund its credit twice.
                ledger.reserve(index, held_request, held_block)?.commit();
            }
            if held_access != 0 {
                self.free.store(free - held_access, SeqCst);
            }
            Ok(AccessPending {
                access: self,
                ledger,
                index,
                goal,
                held_request,
                held_block,
                held_access,
                shrink_request: old_request.saturating_sub(after),
                covered_access: old_access.max(ceiling),
                active: true,
            })
        })
    }

    fn refund<const N: usize>(&self, ledger: &Ledger<N>, amount: usize) {
        if amount != 0 {
            let next = self.free.load(SeqCst).checked_add(amount);
            if let Some(next) = next.filter(|&n| n <= self.limit) {
                self.free.store(next, SeqCst);
            } else {
                // Never create credit to compensate for corrupt state.
                ledger.fail();
            }
        }
    }

    /// Called only after the backend accepted the original generation.
    pub(crate) fn retire<const N: usize>(
        &self,
        ledger: &Ledger<N>,
        index: usize,
        request: usize,
        actual: usize,
    ) {
        self.gate.enter(|| {
            ledger.give_back(index, request, 1);
            self.refund(ledger, actual);
        });
    }
}

impl<const N: usize> AccessPending<'_, N> {
    pub(crate) const fn goal(&self) -> AllocGoal {
        self.goal
    }

    pub(crate) fn settle(mut self, actual: usize) {
        self.access.gate.enter(|| {
            self.ledger.give_back(self.index, self.shrink_request, 0);
            if let Some(refund) = self.covered_access.checked_sub(actual) {
                self.access.refund(self.ledger, refund);
            } else {
                self.ledger.fail();
            }
            self.active = false;
        });
    }
}

impl<const N: usize> Drop for AccessPending<'_, N> {
    fn drop(&mut self) {
        if self.active {
            self.access.gate.enter(|| {
                self.ledger.cancel(self.held_request, self.held_block);
                self.access.refund(self.ledger, self.held_access);
            });
        }
    }
}
