//! An independent, non-Sync one-slot Metadata provider, with no Book internals.
//! One nonzero admission at a time; even a leaked ticket cannot free the slot.
use core::{cell::Cell, mem::size_of};
use kernel::{
    BudgetAxis, BudgetCharge, BudgetCut, BudgetError, BudgetPort, HoldDriver, Metadata,
    Reservation, Settlement, SettlementOutcome, Terminal, Unmetered,
};

#[derive(Clone, Copy, Default)]
struct Balance {
    pending: usize,
    held: usize,
    uncertain: usize,
    corrupt: bool,
}

#[derive(Default)]
struct Meter(Cell<Balance>);

struct Driver<'a> {
    meter: &'a Meter,
    original: BudgetCharge,
    started: bool,
    done: bool,
}

impl Meter {
    fn replace(&self, f: impl FnOnce(&mut Balance)) {
        let mut b = self.0.get();
        f(&mut b);
        self.0.set(b);
    }
}

// SAFETY: Cell confines all state to one thread; no user callbacks. A
// permanent registration owns one at-most-16-byte slot (no reuse while owed).
unsafe impl BudgetPort<Metadata> for Meter {
    type Driver<'a> = Driver<'a>;

    fn try_hold(&self, r: BudgetCharge) -> Result<Reservation<Driver<'_>>, BudgetError> {
        let b = self.0.get();
        let n = r.get(BudgetAxis::Metadata);
        if b.corrupt {
            return Err(BudgetError::CorruptState);
        }
        if r != BudgetCharge::metadata(n) {
            return Err(BudgetError::UnsupportedCoverage);
        }
        let available = if b.pending + b.held + b.uncertain == 0 {
            16
        } else {
            0
        };
        if n > available {
            return Err(BudgetError::Limit {
                cut: BudgetCut::Metadata,
                axis: BudgetAxis::Metadata,
                requested: n,
                available,
            });
        }
        self.replace(|b| b.pending += n);
        // SAFETY: This driver uniquely represents the admission just recorded;
        // a zero-sized charge has no claim on another ticket's balance.
        Ok(unsafe {
            Reservation::from_admitted(Driver {
                meter: self,
                original: r,
                started: false,
                done: false,
            })
        })
    }

    unsafe fn release(&self, r: BudgetCharge) {
        let n = r.get(BudgetAxis::Metadata);
        self.replace(|b| {
            if n <= b.held {
                b.held -= n
            } else {
                b.corrupt = true
            }
        });
    }

    unsafe fn quarantine(&self, r: BudgetCharge) {
        let n = r.get(BudgetAxis::Metadata);
        self.replace(|b| {
            if n <= b.held {
                b.held -= n;
                b.uncertain += n
            } else {
                b.corrupt = true
            }
        });
    }

    unsafe fn resolve(&self, r: BudgetCharge, retained: bool) {
        let n = r.get(BudgetAxis::Metadata);
        self.replace(|b| {
            if n <= b.uncertain {
                b.uncertain -= n;
                if retained {
                    b.held += n;
                }
            } else {
                b.corrupt = true
            }
        });
    }

    fn corrupt(&self) {
        self.replace(|b| b.corrupt = true);
    }
}

impl Driver<'_> {
    fn transfer(&mut self, h: usize, u: usize, bad: bool) -> SettlementOutcome {
        let r = self.original.get(BudgetAxis::Metadata);
        self.done = true;
        let mut b = self.meter.0.get();
        if r > b.pending {
            self.meter.corrupt();
            return SettlementOutcome::UnattributedCorruption;
        }
        b.pending -= r;
        b.held += h;
        b.uncertain += u;
        b.corrupt |= bad;
        self.meter.0.set(b);
        if bad {
            SettlementOutcome::QuarantinedBadSplit
        } else {
            SettlementOutcome::Applied
        }
    }
}

// SAFETY: The immutable amount, single registration and Cell-backed state
// remain attached to this driver. Only Core can deliver a terminal for it.
unsafe impl HoldDriver for Driver<'_> {
    fn original(&self) -> Option<&BudgetCharge> {
        Some(&self.original)
    }
    fn mark_started(&mut self) {
        self.started = true;
    }
    unsafe fn finish(mut self, t: Terminal) -> SettlementOutcome {
        let r = self.original.get(BudgetAxis::Metadata);
        match t.into_settlement() {
            Settlement::CommitAll => self.transfer(r, 0, false),
            Settlement::ConfirmUnused => self.transfer(0, 0, false),
            Settlement::Parts { held, uncertain } => self.transfer(
                held.get(BudgetAxis::Metadata),
                uncertain.get(BudgetAxis::Metadata),
                false,
            ),
            Settlement::BadSplit | Settlement::Untracked => self.transfer(0, r, true),
        }
    }
}

impl Drop for Driver<'_> {
    fn drop(&mut self) {
        if !self.done {
            let u = if self.started {
                self.original.get(BudgetAxis::Metadata)
            } else {
                0
            };
            let _ = self.transfer(0, u, false);
        }
    }
}

fn issue<P: BudgetPort<Metadata>>(port: P, n: usize, h: usize, u: usize) -> SettlementOutcome {
    port.try_hold(BudgetCharge::metadata(n))
        .unwrap()
        .settle_parts(BudgetCharge::metadata(h), BudgetCharge::metadata(u))
}

#[test]
fn external_driver_reports_disposition_and_preserves_evidence() {
    let meter = Meter::default();
    assert_eq!(
        size_of::<Reservation<Driver<'_>>>(),
        size_of::<Driver<'_>>()
    );
    assert_eq!(size_of::<Reservation<Unmetered>>(), 0);
    assert_eq!(
        issue(Unmetered, 4, usize::MAX, 4),
        SettlementOutcome::Untracked
    );
    let t = || {
        <Unmetered as BudgetPort<Metadata>>::try_hold(&Unmetered, BudgetCharge::metadata(1))
            .unwrap()
    };
    assert_eq!(t().commit_all(), SettlementOutcome::Untracked);
    assert_eq!(t().confirm_unused(), SettlementOutcome::Untracked);
    // Identical bounded numbers could describe different resource histories;
    // the driver records the caller's evidence, not a reconstruction of it.
    assert_eq!(issue(&meter, 12, 4, 4), SettlementOutcome::Applied);
    let b = meter.0.get();
    assert_eq!(b.held, 4);
    assert_eq!(b.uncertain, 4);
    // SAFETY: The mock confirms the held and uncertain portions are gone.
    unsafe {
        meter.release(BudgetCharge::metadata(4));
        meter.resolve(BudgetCharge::metadata(4), false);
    }
    assert_eq!(
        issue(&meter, 12, 8, 8),
        SettlementOutcome::QuarantinedBadSplit
    );
    let b = meter.0.get();
    assert!(b.corrupt);
    assert_eq!(b.pending + b.held, 0);
    assert_eq!(b.uncertain, 12);
    assert!(matches!(
        meter.try_hold(BudgetCharge::metadata(1)),
        Err(BudgetError::CorruptState)
    ));
}

#[test]
fn explicitly_untracked_external_driver_is_finished_not_abandoned() {
    struct Audit<'a>(&'a Cell<usize>);

    // SAFETY: The audit counter is not a ledger. None means no charge, and the
    // saturating counter records one terminal call without allocation or unwind.
    unsafe impl HoldDriver for Audit<'_> {
        fn original(&self) -> Option<&BudgetCharge> {
            None
        }
        fn mark_started(&mut self) {}
        unsafe fn finish(self, _: Terminal) -> SettlementOutcome {
            self.0.set(self.0.get().saturating_add(1));
            SettlementOutcome::Untracked
        }
    }

    let finishes = Cell::new(0);
    // SAFETY: Each new explicitly untracked driver has no resource claim.
    let ticket = || unsafe { Reservation::from_admitted(Audit(&finishes)) };
    assert_eq!(ticket().commit_all(), SettlementOutcome::Untracked);
    assert_eq!(ticket().confirm_unused(), SettlementOutcome::Untracked);
    assert_eq!(
        ticket().settle_parts(BudgetCharge::zero(), BudgetCharge::metadata(usize::MAX)),
        SettlementOutcome::Untracked
    );
    assert_eq!(finishes.get(), 3);
}
