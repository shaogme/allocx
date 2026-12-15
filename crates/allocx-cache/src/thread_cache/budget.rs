//! Dual, conservative reservations. No storage can be retained on just a class claim.

use allocx_core::{BudgetPort, Metadata};
use core::{
    array,
    sync::atomic::{AtomicUsize, Ordering},
};

use super::control::Word;

const PRESSURE: usize = 1 << (usize::BITS - 1);
const BYTES: usize = PRESSURE - 1;
const RETRIES: usize = 8;

/// Metadata policy moved into immutable, permanently bound static storage.
/// A shared book can issue a non-copyable port directly; no heap cell or
/// separate static storage for that port is needed.
pub trait CacheMetadata: BudgetPort<Metadata> + Send + Sync + 'static {}

impl<P: BudgetPort<Metadata> + Send + Sync + 'static> CacheMetadata for P {}

/// Hard byte ceilings for **retained backing requests**, not customer live bytes or RSS.
/// A ticket includes the whole normalized class request, even when unused or in transit.
#[derive(Clone, Copy, Debug)]
pub struct CacheBudget<const C: usize> {
    /// Sum of all outstanding tickets. At most `usize::MAX >> 1`.
    pub block_bytes: usize,
    /// Independent ceilings; the sum need not equal the instance limit.
    pub class_bytes: [usize; C],
    /// End automatic pressure at or below this level.
    pub low_bytes: usize,
    /// Enter pressure when crossing this level; no new tickets while set.
    pub high_bytes: usize,
}

/// A generation-independent cache policy. Use `..Default::default()` for disabled options.
#[derive(Clone, Copy, Debug)]
pub struct CachePolicy {
    /// Maximum tickets reserved together. One disables keeping unused local credits.
    pub credit_batch: usize,
    /// Maximum extra blocks requested after satisfying a miss. Zero disables speculation.
    pub refill: usize,
    /// Per-access budget for pressure/epoch maintenance. Must be non-zero.
    pub flush_batch: usize,
    /// Allow explicit transfer of already detached registrations to a maintenance caller.
    #[cfg(feature = "managed-retire")]
    pub managed: bool,
}

impl Default for CachePolicy {
    fn default() -> Self {
        Self {
            credit_batch: 1,
            refill: 0,
            flush_batch: 8,
            #[cfg(feature = "managed-retire")]
            managed: false,
        }
    }
}

impl<const C: usize> CacheBudget<C> {
    pub(super) fn valid(&self) -> bool {
        if self.block_bytes == 0 {
            self.high_bytes == 0 && self.low_bytes == 0
        } else {
            self.block_bytes <= BYTES
                && self.low_bytes < self.high_bytes
                && self.high_bytes <= self.block_bytes
        }
    }
}

pub(super) struct Ledger<const C: usize, W = AtomicUsize> {
    budget: Option<CacheBudget<C>>,
    global: W,
    class: [W; C],
    fault: W,
    attempts: W,
    rejects: W,
    class_rejects: [W; C],
    manual: W,
    automatic: W,
}

pub(super) struct Ticket<'a, const C: usize, W: Word> {
    ledger: &'a Ledger<C, W>,
    index: usize,
    amount: usize,
}

fn increment<W: Word>(value: &W) -> usize {
    let mut old = value.read(Ordering::Relaxed);
    while old != usize::MAX {
        match value.cas(old, old + 1, Ordering::AcqRel) {
            Ok(_) => return old + 1,
            Err(actual) => old = actual,
        }
    }
    old
}

impl<const C: usize, W: Word> Ledger<C, W> {
    pub(super) fn new(budget: Option<CacheBudget<C>>, zero: impl Fn() -> W) -> Self {
        Self {
            budget,
            global: zero(),
            class: array::from_fn(|_| zero()),
            fault: zero(),
            attempts: zero(),
            rejects: zero(),
            class_rejects: array::from_fn(|_| zero()),
            manual: zero(),
            automatic: zero(),
        }
    }

    pub(super) fn enabled(&self) -> bool {
        self.budget.is_some()
    }

    pub(super) fn charged(&self) -> Option<usize> {
        self.budget
            .as_ref()
            .map(|_| self.global.read(Ordering::SeqCst) & BYTES)
    }

    pub(super) fn charges_by_class(&self) -> [usize; C] {
        array::from_fn(|i| self.class[i].read(Ordering::SeqCst))
    }

    pub(super) fn class_rejections(&self) -> [usize; C] {
        array::from_fn(|i| self.class_rejects[i].read(Ordering::Relaxed))
    }

    pub(super) fn attempts(&self) -> usize {
        self.attempts.read(Ordering::Relaxed)
    }

    pub(super) fn rejects(&self) -> usize {
        self.rejects.read(Ordering::Relaxed)
    }

    pub(super) fn request_reclaim(&self) -> usize {
        increment(&self.manual)
    }

    pub(super) fn epoch(&self) -> usize {
        self.manual.read(Ordering::Acquire)
    }

    pub(super) fn pressure_epoch(&self) -> usize {
        self.automatic.read(Ordering::Acquire)
    }

    pub(super) fn faulted(&self) -> bool {
        self.fault.read(Ordering::Acquire) != 0
    }

    pub(super) fn pressure(&self) -> bool {
        self.enabled()
            && (self.global.read(Ordering::SeqCst) & PRESSURE != 0
                || self.faulted()
                || self.pressure_epoch() == usize::MAX)
    }

    pub(super) fn reserve(&self, index: usize, bytes: usize) -> Option<Ticket<'_, C, W>> {
        let ticket = Ticket {
            ledger: self,
            index,
            amount: 0,
        };
        let Some(budget) = &self.budget else {
            return Some(ticket);
        };
        if self.faulted() {
            return None;
        }
        let class = &self.class[index];
        let mut old = class.read(Ordering::SeqCst);
        for _ in 0..RETRIES {
            if bytes > budget.class_bytes[index].saturating_sub(old) {
                break;
            }
            match class.cas(old, old + bytes, Ordering::SeqCst) {
                Err(now) => old = now,
                Ok(_) => {
                    if self.reserve_global(budget, bytes) {
                        return Some(Ticket {
                            ledger: self,
                            index,
                            amount: bytes,
                        });
                    }
                    self.subtract_class(index, bytes);
                    increment(&self.rejects);
                    return None;
                }
            }
        }
        increment(&self.class_rejects[index]);
        None
    }

    fn reserve_global(&self, budget: &CacheBudget<C>, bytes: usize) -> bool {
        let mut old = self.global.read(Ordering::SeqCst);
        for _ in 0..RETRIES {
            if old & PRESSURE != 0 || bytes > budget.block_bytes.saturating_sub(old) {
                return false;
            }
            let mut next = old + bytes;
            if next >= budget.high_bytes {
                next |= PRESSURE;
            }
            increment(&self.attempts);
            match self.global.cas(old, next, Ordering::SeqCst) {
                Err(now) => old = now,
                Ok(_) => {
                    if next & PRESSURE != 0 {
                        increment(&self.automatic);
                    }
                    return true;
                }
            }
        }
        false
    }

    fn subtract_class(&self, index: usize, bytes: usize) {
        let word = &self.class[index];
        let mut old = word.read(Ordering::SeqCst);
        loop {
            let Some(next) = old.checked_sub(bytes) else {
                self.fault.write(1, Ordering::Release);
                return;
            };
            match word.cas(old, next, Ordering::SeqCst) {
                Ok(_) => return,
                Err(now) => old = now,
            }
        }
    }

    // The uniquely owned ticket has already been consumed by a live customer or released
    // upstream. Refund in reverse order; the class remains conservatively overcharged.
    pub(super) fn refund(&self, index: usize, bytes: usize) {
        let Some(budget) = &self.budget else { return };
        if bytes == 0 {
            return;
        }
        let mut old = self.global.read(Ordering::SeqCst);
        loop {
            let Some(mut next) = (old & BYTES).checked_sub(bytes) else {
                self.fault.write(1, Ordering::Release);
                return;
            };
            if old & PRESSURE != 0 && next > budget.low_bytes {
                next |= PRESSURE;
            }
            match self.global.cas(old, next, Ordering::SeqCst) {
                Ok(_) => break,
                Err(now) => old = now,
            }
        }
        self.subtract_class(index, bytes);
    }
}

impl<const C: usize, W: Word> Ticket<'_, C, W> {
    // Responsibility passes to exactly one slot or its local credit pool.
    pub(super) fn commit(mut self) {
        self.amount = 0;
    }
}

impl<const C: usize, W: Word> Drop for Ticket<'_, C, W> {
    fn drop(&mut self) {
        self.ledger.refund(self.index, self.amount);
    }
}

#[cfg(test)]
mod tests {
    use super::{BYTES, CacheBudget, Ledger, Word};
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::{sync::Barrier, thread};

    fn budget() -> CacheBudget<2> {
        CacheBudget {
            block_bytes: 11,
            class_bytes: [8, 9],
            low_bytes: 1,
            high_bytes: 10,
        }
    }

    #[test]
    fn watermarks_exhaustion_and_corrupt_debits_fail_closed() {
        let limit = CacheBudget {
            block_bytes: BYTES,
            class_bytes: [usize::MAX],
            low_bytes: 0,
            high_bytes: BYTES,
        };
        assert!(limit.valid());
        let ledger = Ledger::new(Some(limit), || AtomicUsize::new(0));
        ledger.manual.store(usize::MAX - 1, Ordering::Relaxed);
        assert_eq!(ledger.request_reclaim(), usize::MAX);
        assert_eq!(ledger.request_reclaim(), usize::MAX);
        ledger.automatic.store(usize::MAX - 1, Ordering::Relaxed);
        let full = ledger
            .reserve(0, BYTES)
            .expect("largest representable balance");
        assert_eq!(ledger.charged(), Some(BYTES));
        assert!(ledger.reserve(0, usize::MAX).is_none());
        assert_eq!(ledger.pressure_epoch(), usize::MAX);
        drop(full);
        assert!(ledger.pressure());
        assert_eq!(ledger.charged(), Some(0));
        ledger.refund(0, 1);
        assert!(ledger.faulted());
        assert_eq!(ledger.charged(), Some(0));
        assert!(ledger.reserve(0, 1).is_none());
    }

    static ARRIVED: Barrier = Barrier::new(2);
    static RESUME: Barrier = Barrier::new(2);
    static PAUSE: AtomicBool = AtomicBool::new(true);

    struct PauseAfterFirstCas(AtomicUsize);
    impl Word for PauseAfterFirstCas {
        fn read(&self, order: Ordering) -> usize {
            self.0.read(order)
        }
        fn write(&self, value: usize, order: Ordering) {
            self.0.write(value, order);
        }
        fn cas(&self, old: usize, new: usize, order: Ordering) -> Result<usize, usize> {
            let result = self.0.cas(old, new, order);
            if result.is_ok() && PAUSE.swap(false, Ordering::Relaxed) {
                ARRIVED.wait();
                RESUME.wait();
            }
            result
        }
    }

    #[test]
    fn a_lone_class_claim_is_not_permission_to_cache() {
        let ledger = Ledger::new(Some(budget()), || PauseAfterFirstCas(AtomicUsize::new(0)));
        thread::scope(|scope| {
            let other = scope.spawn(|| ledger.reserve(0, 8).is_none());
            ARRIVED.wait();
            let partial = (ledger.charges_by_class(), ledger.charged());
            let second = ledger.reserve(1, 9);
            RESUME.wait();
            assert_eq!(partial, ([8, 0], Some(0)));
            let live = second.expect("other class can reserve");
            assert!(other.join().expect("thread"));
            assert_eq!(ledger.charges_by_class(), [0, 9]);
            assert_eq!(ledger.charged(), Some(9));
            drop(live);
            assert_eq!(ledger.charges_by_class(), [0, 0]);
            assert_eq!(ledger.charged(), Some(0));
        });
    }
}
