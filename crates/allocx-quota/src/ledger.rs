use allocx_core::{BudgetAxis, BudgetCharge, BudgetCut, BudgetError, SettlementOutcome};

use crate::metrics::{
    AxisSnapshot, BookStatus, BudgetLimits, BudgetSnapshot, OwnerBalance, OwnerSnapshot,
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Identity {
    pub(crate) index: usize,
    pub(crate) generation: usize,
    pub(crate) cut: BudgetCut,
}

#[derive(Clone, Copy)]
pub(crate) enum Transition<'a> {
    Settle {
        reserved: &'a BudgetCharge,
        held: &'a BudgetCharge,
        unknown: &'a BudgetCharge,
    },
    Release(&'a BudgetCharge),
    Quarantine(&'a BudgetCharge),
    Resolve(&'a BudgetCharge, bool),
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

impl<'a> Transition<'a> {
    fn valid(self) -> bool {
        let Self::Settle {
            reserved,
            held,
            unknown,
        } = self
        else {
            return true;
        };
        BudgetAxis::all().into_iter().all(|axis| {
            held.get(axis)
                .checked_add(unknown.get(axis))
                .is_some_and(|used| used <= reserved.get(axis))
        })
    }

    fn amount(self) -> &'a BudgetCharge {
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

    fn can_debit(self, amount: usize, owner: OwnerBalance, row: &AxisSnapshot) -> bool {
        // A zero dimension neither reads nor writes anybody's funds. On a
        // touched dimension prove every later debit and destination addition
        // fits. A damaged aggregate is not evidence for partial cleanup.
        amount == 0
            || (self.available(owner) >= amount
                && owner.pending <= row.pending
                && owner.held <= row.held
                && owner.uncertain <= row.uncertain
                && row
                    .pending
                    .checked_add(row.held)
                    .and_then(|n| n.checked_add(row.uncertain))
                    == Some(row.charged))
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
            axes[i].limit = limits.limit(BudgetAxis::all()[i]);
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
        for axis in BudgetAxis::all() {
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
        for axis in BudgetAxis::all() {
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

    #[cold]
    pub(crate) fn reject_split(
        &mut self,
        id: Identity,
        reserved: &BudgetCharge,
    ) -> SettlementOutcome {
        self.corrupt = true;
        self.transfer_checked(
            id,
            Transition::Settle {
                reserved,
                held: &BudgetCharge::zero(),
                unknown: reserved,
            },
            SettlementOutcome::QuarantinedBadSplit,
        )
    }

    #[inline]
    pub(crate) fn transfer(&mut self, id: Identity, movement: Transition<'_>) -> SettlementOutcome {
        // Defend the ledger even against a malformed internal split. A wrong
        // identity or insufficient pending funds takes precedence over isolation.
        if !movement.valid() {
            return self.reject_split(id, movement.amount());
        }
        self.transfer_checked(id, movement, SettlementOutcome::Applied)
    }

    #[inline(always)]
    fn transfer_checked(
        &mut self,
        id: Identity,
        movement: Transition<'_>,
        outcome: SettlementOutcome,
    ) -> SettlementOutcome {
        self.tick();
        if !self.valid(id) {
            self.corrupt = true;
            return SettlementOutcome::UnattributedCorruption;
        }
        let amount = movement.amount();
        let owner = &mut self.owners[id.index];
        if BudgetAxis::all().into_iter().any(|axis| {
            let i = axis as usize;
            !movement.can_debit(amount.get(axis), owner.balances[i], &self.axes[i])
        }) {
            self.corrupt = true;
            return SettlementOutcome::UnattributedCorruption;
        }
        for axis in BudgetAxis::all() {
            if amount.get(axis) != 0 {
                let i = axis as usize;
                movement.apply(&mut owner.balances[i], &mut self.axes[i], axis);
            }
        }
        outcome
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
        BudgetSnapshot::from_parts(
            self.axes,
            BookStatus {
                sequence: self.sequence,
                stopped: self.stopped,
                corrupt: self.corrupt,
                counters_saturated: self.saturated,
                bootstrap_bytes: self.bootstrap,
            },
        )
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
    assert!(ledger.snapshot().corrupt());
    let mut ledger = Ledger::<1>::new(BudgetLimits::unlimited());
    ledger.owners[0].generation = usize::MAX;
    assert!(matches!(
        ledger.bind(BudgetCut::Endpoint),
        Err(BudgetError::MetadataExhausted)
    ));
}

#[cfg(test)]
#[test]
fn stale_wrong_cut_or_short_owner_never_moves_even_a_valid_axis() {
    for fault in 0..6 {
        let mut ledger = Ledger::<2>::new(BudgetLimits::unlimited());
        let stale = ledger.bind(BudgetCut::Vm).expect("free test registration");
        ledger.unbind(stale);
        let fresh = ledger.bind(BudgetCut::Vm).expect("free test registration");
        let other = ledger.bind(BudgetCut::Vm).expect("free test registration");
        let r = BudgetCharge::vm(3, 2, 1);
        ledger.admit(fresh, r).expect("test reservation fits");
        ledger.admit(other, r).expect("test reservation fits");
        let id = match fault {
            0 => stale,
            1 => Identity {
                cut: BudgetCut::Rebuild,
                ..fresh
            },
            2 => Identity {
                index: usize::MAX,
                ..fresh
            },
            3 => {
                // Simulate detected lost attribution on the last dimension.
                ledger.owners[fresh.index].balances[BudgetAxis::Reservation as usize].pending -= 1;
                fresh
            }
            4 => {
                ledger.axes[BudgetAxis::Reservation as usize].pending = 1;
                fresh
            }
            _ => {
                ledger.axes[BudgetAxis::Reservation as usize].charged = 0;
                fresh
            }
        };
        let before = ledger.snapshot();
        let owners = ledger.owners;
        assert_eq!(
            ledger.reject_split(id, &r),
            SettlementOutcome::UnattributedCorruption
        );
        assert_eq!(
            ledger.transfer(
                id,
                Transition::Settle {
                    reserved: &r,
                    held: &r,
                    unknown: &BudgetCharge::zero(),
                }
            ),
            SettlementOutcome::UnattributedCorruption
        );
        assert_eq!(ledger.owners, owners);
        for axis in BudgetAxis::all() {
            assert_eq!(ledger.snapshot().axis(axis), before.axis(axis));
        }
        assert_eq!(ledger.admit(other, r), Err(BudgetError::CorruptState));
        let expected = if fault < 4 {
            SettlementOutcome::Applied
        } else {
            SettlementOutcome::UnattributedCorruption
        };
        assert_eq!(
            ledger.transfer(
                other,
                Transition::Settle {
                    reserved: &r,
                    held: &BudgetCharge::zero(),
                    unknown: &BudgetCharge::zero(),
                }
            ),
            expected
        );
    }
}
