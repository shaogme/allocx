use allocx_core::{BudgetAxis, BudgetCharge, BudgetCut, BudgetError};

use crate::metrics::{AxisSnapshot, BudgetLimits, BudgetSnapshot, OwnerBalance, OwnerSnapshot};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Identity {
    pub(crate) index: usize,
    pub(crate) generation: usize,
    pub(crate) cut: BudgetCut,
}

#[derive(Clone, Copy)]
pub(crate) enum Transition {
    Settle {
        reserved: BudgetCharge,
        held: BudgetCharge,
        unknown: BudgetCharge,
    },
    Release(BudgetCharge),
    Quarantine(BudgetCharge),
    Resolve(BudgetCharge, bool),
}

pub(crate) struct Ledger<const N: usize> {
    owners: [OwnerSnapshot; N],
    axes: [AxisSnapshot; 7],
    retained_cut: Option<BudgetCut>,
    sequence: usize,
    saturated: bool,
    stopped: bool,
    corrupt: bool,
    bootstrap: usize,
}

impl Transition {
    fn valid(self) -> bool {
        let Self::Settle {
            reserved,
            held,
            unknown,
        } = self
        else {
            return true;
        };
        BudgetAxis::ALL.into_iter().all(|axis| {
            held.get(axis)
                .checked_add(unknown.get(axis))
                .is_some_and(|used| used <= reserved.get(axis))
        })
    }

    fn amount(self) -> BudgetCharge {
        match self {
            Self::Settle { reserved, .. } => reserved,
            Self::Release(x) | Self::Quarantine(x) | Self::Resolve(x, _) => x,
        }
    }

    fn available(self, row: OwnerBalance) -> usize {
        match self {
            Self::Settle { .. } => row.pending,
            Self::Release(_) | Self::Quarantine(_) => row.held,
            Self::Resolve(_, _) => row.uncertain,
        }
    }

    fn apply(self, owner: &mut OwnerBalance, row: &mut AxisSnapshot, axis: BudgetAxis) {
        // The validated source covers the full debit. All destinations are
        // partitions of the same charged total; none can exceed that total.
        let amount = self.amount().get(axis);
        match self {
            Self::Settle { held, unknown, .. } => {
                owner.pending -= amount;
                row.pending -= amount;
                owner.held += held.get(axis);
                row.held += held.get(axis);
                owner.uncertain += unknown.get(axis);
                row.uncertain += unknown.get(axis);
                row.charged -= amount - held.get(axis) - unknown.get(axis);
            }
            Self::Release(_) => {
                owner.held -= amount;
                row.held -= amount;
                row.charged -= amount;
            }
            Self::Quarantine(_) => {
                owner.held -= amount;
                row.held -= amount;
                owner.uncertain += amount;
                row.uncertain += amount;
            }
            Self::Resolve(_, retained) => {
                owner.uncertain -= amount;
                row.uncertain -= amount;
                if retained {
                    owner.held += amount;
                    row.held += amount;
                } else {
                    row.charged -= amount;
                }
            }
        }
        row.peak_held = row.peak_held.max(row.held);
    }
}

impl<const N: usize> Ledger<N> {
    pub(crate) const fn new(limits: BudgetLimits) -> Self {
        const EMPTY: OwnerSnapshot = OwnerSnapshot {
            generation: 0,
            cut: None,
            balances: [OwnerBalance {
                held: 0,
                pending: 0,
                uncertain: 0,
            }; 7],
        };
        let mut axes = [AxisSnapshot {
            held: 0,
            pending: 0,
            uncertain: 0,
            charged: 0,
            limit: 0,
            peak_held: 0,
            peak_charged: 0,
            attempted: 0,
            attempted_overflow: false,
            rejected: 0,
        }; 7];
        let mut i = 0;
        while i < axes.len() {
            axes[i].limit = limits.limit(BudgetAxis::ALL[i]);
            i += 1;
        }
        Self {
            owners: [EMPTY; N],
            axes,
            retained_cut: None,
            sequence: 0,
            saturated: false,
            stopped: false,
            corrupt: false,
            bootstrap: 0,
        }
    }

    pub(crate) fn bootstrap(&mut self, size: usize) -> Result<(), BudgetError> {
        let row = &mut self.axes[BudgetAxis::Metadata as usize];
        if size > row.limit {
            return Err(BudgetError::Limit {
                cut: BudgetCut::Metadata,
                axis: BudgetAxis::Metadata,
                requested: size,
                available: row.limit,
            });
        }
        row.held = size;
        row.charged = size;
        row.peak_charged = size;
        row.peak_held = size;
        row.attempted = size;
        self.bootstrap = size;
        Ok(())
    }

    fn tick(&mut self) {
        self.sequence = self.sequence.saturating_add(1);
        self.saturated |= self.sequence == usize::MAX;
    }

    fn check_open(&self) -> Result<(), BudgetError> {
        if self.corrupt {
            Err(BudgetError::CorruptState)
        } else if self.stopped {
            Err(BudgetError::Closed)
        } else {
            Ok(())
        }
    }

    pub(crate) fn bind(&mut self, cut: BudgetCut) -> Result<Identity, BudgetError> {
        self.check_open()?;
        let retained = matches!(cut, BudgetCut::Lease | BudgetCut::Page);
        if retained && self.retained_cut.is_some_and(|prior| prior != cut) {
            return Err(BudgetError::UnsupportedCoverage);
        }
        let (index, owner) = self
            .owners
            .iter_mut()
            .enumerate()
            .find(|(_, entry)| entry.cut.is_none() && entry.generation != usize::MAX)
            .ok_or(BudgetError::MetadataExhausted)?;
        if retained {
            self.retained_cut = Some(cut);
        }
        owner.cut = Some(cut);
        owner.generation += 1;
        let id = Identity {
            index,
            generation: owner.generation,
            cut,
        };
        self.tick();
        Ok(id)
    }

    fn valid(&self, id: Identity) -> bool {
        self.owners
            .get(id.index)
            .is_some_and(|owner| owner.cut == Some(id.cut) && owner.generation == id.generation)
    }

    pub(crate) fn unbind(&mut self, id: Identity) {
        self.tick();
        if !self.valid(id) {
            self.corrupt = true;
            return;
        }
        let owner = &mut self.owners[id.index];
        if owner
            .balances
            .iter()
            .all(|row| *row == OwnerBalance::default())
        {
            owner.cut = None;
        }
    }

    pub(crate) fn admit(&mut self, id: Identity, charge: BudgetCharge) -> Result<(), BudgetError> {
        self.tick();
        self.check_open()?;
        if !self.valid(id) {
            self.corrupt = true;
            return Err(BudgetError::CorruptState);
        }
        if !charge.supported_by(id.cut) {
            return Err(BudgetError::UnsupportedCoverage);
        }
        let mut refusal = None;
        for axis in BudgetAxis::ALL {
            let requested = charge.get(axis);
            if requested == 0 {
                continue;
            }
            let row = &mut self.axes[axis as usize];
            let Some(available) = row.limit.checked_sub(row.charged) else {
                self.corrupt = true;
                return Err(BudgetError::CorruptState);
            };
            let attempted = row.charged.checked_add(requested);
            row.attempted = row.attempted.max(attempted.unwrap_or(usize::MAX));
            row.attempted_overflow |= attempted.is_none();
            self.saturated |= row.attempted_overflow;
            if refusal.is_none() && requested > available {
                refusal = Some(BudgetError::Limit {
                    cut: id.cut,
                    axis,
                    requested,
                    available,
                });
                row.rejected = row.rejected.saturating_add(1);
                self.saturated |= row.rejected == usize::MAX;
            }
        }
        if let Some(error) = refusal {
            return Err(error);
        }
        for axis in BudgetAxis::ALL {
            let value = charge.get(axis);
            if value != 0 {
                let row = &mut self.axes[axis as usize];
                row.pending += value;
                row.charged += value;
                row.peak_charged = row.peak_charged.max(row.charged);
                self.owners[id.index].balances[axis as usize].pending += value;
            }
        }
        Ok(())
    }

    pub(crate) fn transfer(&mut self, id: Identity, mut movement: Transition) {
        self.tick();
        if !self.valid(id) {
            self.corrupt = true;
            return;
        }
        let amount = movement.amount();
        if !movement.valid() {
            // No part of the failed split is trustworthy. Keep the entire
            // reservation charged, without consuming another owner's funds.
            self.corrupt = true;
            movement = Transition::Settle {
                reserved: amount,
                held: BudgetCharge::ZERO,
                unknown: amount,
            };
        }
        let owner = &mut self.owners[id.index];
        if BudgetAxis::ALL
            .into_iter()
            .any(|axis| movement.available(owner.balances[axis as usize]) < amount.get(axis))
        {
            self.corrupt = true;
            return;
        }
        for axis in BudgetAxis::ALL {
            if amount.get(axis) != 0 {
                let i = axis as usize;
                movement.apply(&mut owner.balances[i], &mut self.axes[i], axis);
            }
        }
    }

    pub(crate) fn stop(&mut self) {
        self.tick();
        self.stopped = true;
    }

    pub(crate) fn poison(&mut self) {
        self.tick();
        self.corrupt = true;
    }

    pub(crate) fn owner(&self, index: usize) -> Option<OwnerSnapshot> {
        self.owners.get(index).copied()
    }

    pub(crate) fn snapshot(&self) -> BudgetSnapshot {
        let [
            overlap,
            blocks,
            transient,
            retained,
            metadata,
            committed,
            reservation,
        ] = self.axes;
        BudgetSnapshot {
            overlap,
            blocks,
            transient,
            retained,
            metadata,
            committed,
            reservation,
            sequence: self.sequence,
            stopped: self.stopped,
            corrupt: self.corrupt,
            counters_saturated: self.saturated,
            bootstrap_bytes: self.bootstrap,
        }
    }
}

#[cfg(test)]
#[test]
fn stale_registration_or_exhausted_generation_never_grants_credit() {
    let mut ledger = Ledger::<1>::new(BudgetLimits::unlimited());
    let id = ledger.bind(BudgetCut::Endpoint).expect("first slot");
    ledger.unbind(id);
    let next = ledger.bind(BudgetCut::Endpoint).expect("new owner");
    assert_ne!(id.generation, next.generation);
    assert_eq!(
        ledger.admit(id, BudgetCharge::overlap(1, 1)),
        Err(BudgetError::CorruptState)
    );
    assert!(ledger.snapshot().corrupt);
    let mut ledger = Ledger::<1>::new(BudgetLimits::unlimited());
    ledger.owners[0].generation = usize::MAX;
    assert!(matches!(
        ledger.bind(BudgetCut::Endpoint),
        Err(BudgetError::MetadataExhausted)
    ));
}
