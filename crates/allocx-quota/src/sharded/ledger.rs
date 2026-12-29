use core::sync::atomic::Ordering::SeqCst;

use allocx_core::AllocError;
use allocx_observe::{Padded, SnapshotError};

use crate::QuotaLimits;

#[cfg(not(all(test, not(miri))))]
use core::sync::atomic::AtomicUsize;

#[cfg(all(test, not(miri)))]
use {
    core::array,
    loom::{
        model::Builder,
        sync::{Arc, atomic::AtomicUsize},
        thread,
    },
};

/// Invalid configuration, detected before the allocator is used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuotaInitReason {
    /// At least one lane is required.
    ZeroLanes,
    /// Significant bits of bytes plus effective block count exceed a word.
    LimitsNotPackable,
    /// Low must be at most high, which must fit the effective limits.
    InvalidWatermarks,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Amount {
    bytes: usize,
    blocks: usize,
}

/// Idle allowances. A miss may refill to low; exceeding high drains to low.
/// Both are per lane, not per thread. Zero in both fields disables caching.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Watermarks {
    low: Amount,
    high: Amount,
}

/// A simultaneous local accounting result. Idle allowances are not live blocks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuotaSnapshot {
    live: Amount,
    cached: Amount,
    global: Amount,
}

#[derive(Clone, Copy)]
pub(crate) struct Config {
    maximum: Amount,
    block_bits: u32,
    marks: Watermarks,
}

pub(crate) struct Ledger<const N: usize> {
    config: Config,
    poisoned: AtomicUsize,
    global: Padded<AtomicUsize>,
    lanes: [Padded<AtomicUsize>; N],
}

pub(crate) struct Reservation<'a, const N: usize> {
    ledger: &'a Ledger<N>,
    amount: Amount,
}

impl Amount {
    const ZERO: Self = Self {
        bytes: 0,
        blocks: 0,
    };

    const fn from_limits(limits: QuotaLimits) -> Self {
        Self {
            bytes: limits.max_live_bytes(),
            blocks: limits.max_live_blocks(),
        }
    }

    const fn fits(self, balance: Self) -> bool {
        self.bytes <= balance.bytes && self.blocks <= balance.blocks
    }

    fn checked_add(self, other: Self) -> Option<Self> {
        Some(Self {
            bytes: self.bytes.checked_add(other.bytes)?,
            blocks: self.blocks.checked_add(other.blocks)?,
        })
    }

    fn checked_sub(self, other: Self) -> Option<Self> {
        Some(Self {
            bytes: self.bytes.checked_sub(other.bytes)?,
            blocks: self.blocks.checked_sub(other.blocks)?,
        })
    }

    fn return_to(self, marks: Watermarks) -> Self {
        Self {
            bytes: if self.bytes > marks.high.bytes {
                marks.low.bytes
            } else {
                self.bytes
            },
            blocks: if self.blocks > marks.high.blocks {
                marks.low.blocks
            } else {
                self.blocks
            },
        }
    }
}

impl Watermarks {
    /// Bypasses lane caches and debits the global pair directly.
    pub const fn global() -> Self {
        Self {
            low: Amount::ZERO,
            high: Amount::ZERO,
        }
    }

    /// Selects low and high idle allowances in requested bytes and blocks.
    /// The quota constructor checks these against the effective limits.
    pub const fn new(low: QuotaLimits, high: QuotaLimits) -> Self {
        Self {
            low: Amount::from_limits(low),
            high: Amount::from_limits(high),
        }
    }
}

impl QuotaSnapshot {
    /// Committed requested bytes, excluding idle allowances.
    pub const fn live_requested_bytes(self) -> usize {
        self.live.bytes
    }

    /// Committed live blocks.
    pub const fn live_blocks(self) -> usize {
        self.live.blocks
    }

    /// Sum of usable per-lane idle allowances.
    pub const fn cached(self) -> QuotaLimits {
        QuotaLimits::new(self.cached.bytes, self.cached.blocks)
    }

    /// Free allowance currently available in the global pool.
    pub const fn global(self) -> QuotaLimits {
        QuotaLimits::new(self.global.bytes, self.global.blocks)
    }
}

impl Config {
    pub(crate) const fn check(
        lanes: usize,
        limits: QuotaLimits,
        marks: Watermarks,
    ) -> Result<Self, QuotaInitReason> {
        if lanes == 0 {
            return Err(QuotaInitReason::ZeroLanes);
        }
        let bytes = limits.max_live_bytes();
        let blocks = limits.max_live_blocks();
        // Every live request accounts for at least one byte.
        let maximum = if blocks == 0 || bytes == 0 {
            Amount::ZERO
        } else {
            Amount {
                bytes,
                blocks: if blocks < bytes { blocks } else { bytes },
            }
        };
        let block_bits = usize::BITS - maximum.blocks.leading_zeros();
        if block_bits > maximum.bytes.leading_zeros() {
            return Err(QuotaInitReason::LimitsNotPackable);
        }
        if !marks.low.fits(marks.high) || !marks.high.fits(maximum) {
            return Err(QuotaInitReason::InvalidWatermarks);
        }
        Ok(Self {
            maximum,
            block_bits,
            marks,
        })
    }

    const fn pack(self, amount: Amount) -> usize {
        // block_bits is strictly below the word width: nonzero blocks
        // require at least one byte bit, and the zero limit uses zero bits.
        (amount.bytes << self.block_bits) | amount.blocks
    }

    fn decode(self, word: usize) -> Amount {
        Amount {
            bytes: word >> self.block_bits,
            blocks: word & ((1 << self.block_bits) - 1),
        }
    }
}

impl<const N: usize> Ledger<N> {
    #[cfg(not(all(test, not(miri))))]
    pub(crate) const fn new(config: Config) -> Self {
        Self {
            config,
            poisoned: AtomicUsize::new(0),
            global: Padded::new(AtomicUsize::new(config.pack(config.maximum))),
            lanes: [const { Padded::new(AtomicUsize::new(0)) }; N],
        }
    }

    #[cfg(all(test, not(miri)))]
    pub(crate) fn new(config: Config) -> Self {
        Self {
            config,
            poisoned: AtomicUsize::new(0),
            global: Padded::new(AtomicUsize::new(config.pack(config.maximum))),
            lanes: array::from_fn(|_| Padded::new(AtomicUsize::new(0))),
        }
    }

    pub(crate) fn fail(&self) -> AllocError {
        self.poisoned.store(1, SeqCst);
        AllocError::corrupt_state()
    }

    pub(crate) fn check_admission(&self) -> Result<(), AllocError> {
        if self.poisoned.load(SeqCst) != 0 {
            Err(AllocError::corrupt_state())
        } else {
            Ok(())
        }
    }

    pub(crate) fn cancel(&self, bytes: usize, blocks: usize) {
        let _ = self.refund(Amount { bytes, blocks });
    }

    fn check(&self, amount: Amount, limit: Amount) -> Result<Amount, AllocError> {
        if amount.fits(limit) {
            Ok(amount)
        } else {
            Err(self.fail())
        }
    }

    fn debit(
        &self,
        word: &AtomicUsize,
        limit: Amount,
        request: Amount,
        top_up: Amount,
    ) -> Result<Option<Amount>, AllocError> {
        let mut old = word.load(SeqCst);
        loop {
            let balance = self.check(self.config.decode(old), limit)?;
            let Some(after) = balance.checked_sub(request) else {
                return Ok(None);
            };
            let extra = Amount {
                bytes: after.bytes.min(top_up.bytes),
                blocks: after.blocks.min(top_up.blocks),
            };
            let next = after.checked_sub(extra).ok_or_else(|| self.fail())?;
            // A single CAS reserves both dimensions, never two independent adds.
            match word.compare_exchange(old, self.config.pack(next), SeqCst, SeqCst) {
                Ok(_) => return Ok(Some(extra)),
                Err(actual) => old = actual,
            }
        }
    }

    fn credit(
        &self,
        word: &AtomicUsize,
        amount: Amount,
        marks: Watermarks,
    ) -> Result<Amount, AllocError> {
        let mut old = word.load(SeqCst);
        loop {
            let balance = self.check(self.config.decode(old), marks.high)?;
            let total = balance.checked_add(amount).ok_or_else(|| self.fail())?;
            self.check(total, self.config.maximum)?;
            let keep = total.return_to(marks);
            let excess = total.checked_sub(keep).ok_or_else(|| self.fail())?;
            match word.compare_exchange(old, self.config.pack(keep), SeqCst, SeqCst) {
                Ok(_) => return Ok(excess),
                Err(actual) => old = actual,
            }
        }
    }

    fn refund(&self, amount: Amount) -> Result<(), AllocError> {
        if amount != Amount::ZERO {
            let marks = Watermarks {
                low: Amount::ZERO,
                high: self.config.maximum,
            };
            self.credit(self.global.get(), amount, marks)?;
        }
        Ok(())
    }

    fn merge(&self, index: usize, amount: Amount) -> Result<(), AllocError> {
        if amount == Amount::ZERO {
            return Ok(());
        }
        let marks = self.config.marks;
        if !amount.fits(marks.high) {
            return self.refund(amount);
        }
        let excess = self.credit(self.lanes[index].get(), amount, marks)?;
        self.refund(excess)
    }

    fn transfer(&self, lane: &AtomicUsize) -> Result<(), AllocError> {
        // After the swap this stack frame owns the idle pair until publication.
        // There is no callback, fallible resource acquisition or unwind point.
        let idle = self.check(
            self.config.decode(lane.swap(0, SeqCst)),
            self.config.marks.high,
        )?;
        self.refund(idle)
    }

    pub(crate) fn collect(&self) -> Result<(), AllocError> {
        if self.poisoned.load(SeqCst) != 0 {
            return Err(AllocError::corrupt_state());
        }
        if self.config.marks.high != Amount::ZERO {
            for lane in &self.lanes {
                self.transfer(lane.get())?;
            }
        }
        Ok(())
    }

    pub(crate) fn reserve(
        &self,
        index: usize,
        bytes: usize,
        blocks: usize,
    ) -> Result<Reservation<'_, N>, AllocError> {
        if self.poisoned.load(SeqCst) != 0 {
            return Err(AllocError::corrupt_state());
        }
        let request = Amount { bytes, blocks };
        if !request.fits(self.config.maximum) {
            return Err(AllocError::quota_exceeded());
        }
        let marks = self.config.marks;
        let mut top_up = Amount::ZERO;
        if request.fits(marks.high) {
            let lane = self.lanes[index].get();
            if self
                .debit(lane, marks.high, request, Amount::ZERO)?
                .is_some()
            {
                return Ok(Reservation {
                    ledger: self,
                    amount: request,
                });
            }
            let idle = self.config.decode(lane.load(SeqCst));
            top_up.bytes = marks.low.bytes.saturating_sub(idle.bytes);
            if blocks != 0 {
                top_up.blocks = marks.low.blocks.saturating_sub(idle.blocks);
            }
        }
        let global = self.global.get();
        let maximum = self.config.maximum;
        if let Some(extra) = self.debit(global, maximum, request, top_up)? {
            let reservation = Reservation {
                ledger: self,
                amount: request,
            };
            self.merge(index, extra)?;
            return Ok(reservation);
        }
        // Just one sweep: a concurrent refill may take credit behind us.
        if marks.high != Amount::ZERO {
            self.collect()?;
            if self
                .debit(global, maximum, request, Amount::ZERO)?
                .is_some()
            {
                return Ok(Reservation {
                    ledger: self,
                    amount: request,
                });
            }
        }
        Err(AllocError::quota_exceeded())
    }

    pub(crate) fn give_back(&self, index: usize, bytes: usize, blocks: usize) {
        // All arithmetic anomalies poison the ledger and isolate the credit.
        // Release cannot signal an error or undo a completed inner operation.
        let _ = self.merge(index, Amount { bytes, blocks });
    }

    pub(crate) fn read(&self) -> Result<QuotaSnapshot, SnapshotError> {
        // A speculative sample might combine instants. Never poison or use
        // unchecked arithmetic until the observer validates the whole result.
        if self.poisoned.load(SeqCst) != 0 {
            return Err(SnapshotError::Corrupt);
        }
        let global = self.config.decode(self.global.get().load(SeqCst));
        let mut cached = Amount::ZERO;
        for lane in &self.lanes {
            let idle = self.config.decode(lane.get().load(SeqCst));
            if !idle.fits(self.config.marks.high) {
                return Err(SnapshotError::Corrupt);
            }
            cached = cached.checked_add(idle).ok_or(SnapshotError::Corrupt)?;
        }
        let live = self
            .config
            .maximum
            .checked_sub(global)
            .and_then(|left| left.checked_sub(cached))
            .ok_or(SnapshotError::Corrupt)?;
        if live.blocks > live.bytes || (live.blocks == 0 && live.bytes != 0) {
            return Err(SnapshotError::Corrupt);
        }
        Ok(QuotaSnapshot {
            live,
            cached,
            global,
        })
    }
}

impl<const N: usize> Reservation<'_, N> {
    pub(crate) fn commit(mut self) {
        self.amount = Amount::ZERO;
    }
}

impl<const N: usize> Drop for Reservation<'_, N> {
    fn drop(&mut self) {
        let _ = self.ledger.refund(self.amount);
    }
}

#[cfg(all(test, not(miri)))]
fn explore(run: impl Fn() + Send + Sync + 'static) {
    let mut builder = Builder::new();
    builder.preemption_bound = Some(2);
    builder.check(run);
}

#[cfg(all(test, not(miri)))]
fn model(bytes: usize, blocks: usize) -> Ledger<2> {
    let limit = QuotaLimits::new(bytes, blocks);
    let marks = Watermarks::new(QuotaLimits::new(0, 0), limit);
    Ledger::new(Config::check(2, limit, marks).expect("small limits"))
}

#[cfg(all(test, not(miri)))]
#[test]
fn loom_one_winner_for_last_block_and_unchanged_bytes() {
    explore(|| {
        let ledger = Arc::new(model(3, 1));
        let worker = ledger.clone();
        let a = thread::spawn(move || worker.reserve(0, 2, 1).map(Reservation::commit));
        let b = ledger.reserve(1, 1, 1).map(Reservation::commit);
        let a = a.join().expect("worker");
        assert_ne!(a.is_ok(), b.is_ok());
        let bytes = if a.is_ok() { 2 } else { 1 };
        let used = ledger.read().expect("after join");
        assert_eq!(used.live_blocks(), 1);
        assert_eq!(used.live_requested_bytes(), bytes);
        ledger.give_back(0, bytes, 1);
        assert_eq!(ledger.read().expect("empty").live_blocks(), 0);
    });
}

#[cfg(all(test, not(miri)))]
#[test]
fn loom_failed_inner_refunds_and_repeated_balance_is_fungible() {
    explore(|| {
        let ledger = Arc::new(model(2, 1));
        let worker = ledger.clone();
        let rollback = thread::spawn(move || {
            if let Ok(guard) = worker.reserve(0, 2, 1) {
                thread::yield_now();
                drop(guard);
            }
        });
        if let Ok(guard) = ledger.reserve(0, 2, 1) {
            guard.commit();
            ledger.give_back(1, 2, 1);
        }
        rollback.join().expect("worker");
        assert_eq!(ledger.read().expect("empty").live_blocks(), 0);
        ledger.reserve(1, 2, 1).expect("full credit").commit();
        assert_eq!(ledger.read().expect("full").live_requested_bytes(), 2);
    });
}

#[cfg(all(test, not(miri)))]
#[test]
fn loom_concurrent_pressure_sweeps_do_not_duplicate_transfers() {
    explore(|| {
        let ledger = Arc::new(model(2, 2));
        ledger.reserve(0, 2, 2).expect("setup").commit();
        ledger.give_back(0, 1, 1);
        ledger.give_back(1, 1, 1);
        let worker = ledger.clone();
        let a = thread::spawn(move || worker.reserve(0, 2, 1).map(Reservation::commit));
        let b = ledger.reserve(1, 2, 1).map(Reservation::commit);
        let a = a.join().expect("worker");
        assert!(!(a.is_ok() && b.is_ok()));
        if a.is_ok() || b.is_ok() {
            ledger.give_back(0, 2, 1);
        }
        ledger.collect().expect("quiescent sweep");
        assert_eq!(
            ledger.read().expect("empty").global(),
            QuotaLimits::new(2, 2)
        );
    });
}

#[cfg(all(test, not(miri)))]
#[test]
fn loom_one_sweep_can_refuse_then_quiescence_recovers() {
    explore(|| {
        let limit = QuotaLimits::new(128, 2);
        let marks = Watermarks::new(QuotaLimits::new(32, 0), QuotaLimits::new(64, 1));
        let ledger = Ledger::<2>::new(Config::check(2, limit, marks).expect("valid"));
        ledger.reserve(0, 128, 2).expect("setup").commit();
        ledger.give_back(0, 64, 1);
        ledger.give_back(1, 64, 1);
        ledger.transfer(ledger.lanes[0].get()).expect("first lane");
        ledger.reserve(0, 1, 1).expect("behind sweep").commit();
        ledger.give_back(0, 1, 1);
        ledger.transfer(ledger.lanes[1].get()).expect("second lane");
        assert_eq!(
            ledger.read().expect("idle").global(),
            QuotaLimits::new(95, 1)
        );
        let request = Amount {
            bytes: 120,
            blocks: 1,
        };
        assert_eq!(
            ledger.debit(
                ledger.global.get(),
                ledger.config.maximum,
                request,
                Amount::ZERO
            ),
            Ok(None)
        );
        ledger.reserve(0, 120, 1).expect("next sweep").commit();
        assert_eq!(ledger.read().expect("live").live_requested_bytes(), 120);
    });
}

#[cfg(all(test, not(miri)))]
#[test]
fn loom_impossible_credit_is_quarantined_not_wrapped() {
    explore(|| {
        let ledger = model(2, 1);
        assert_eq!(
            ledger.refund(Amount {
                bytes: 1,
                blocks: 1
            }),
            Err(AllocError::corrupt_state())
        );
        assert_eq!(
            ledger.reserve(0, 1, 1).err(),
            Some(AllocError::corrupt_state())
        );
        assert_eq!(ledger.read(), Err(SnapshotError::Corrupt));
    });
}

#[cfg(all(test, not(miri)))]
#[test]
fn loom_stalled_release_and_in_transit_credit_cannot_be_spent_twice() {
    explore(|| {
        let ledger = Arc::new(model(2, 1));
        ledger.reserve(0, 2, 1).expect("allocate").commit();
        let compete = ledger.clone();
        // The inner release is paused; the owner has not returned credit.
        thread::spawn(move || {
            assert_eq!(
                compete.reserve(1, 2, 1).err(),
                Some(AllocError::quota_exceeded())
            );
        })
        .join()
        .expect("compete");
        ledger.give_back(0, 2, 1);
        let sweep = ledger.clone();
        let worker = thread::spawn(move || sweep.collect());
        let paid = ledger.reserve(1, 2, 1).map(Reservation::commit).is_ok();
        worker.join().expect("sweep").expect("valid");
        if paid {
            assert_eq!(ledger.read().expect("one").live_blocks(), 1);
            ledger.give_back(0, 2, 1);
        }
        ledger.collect().expect("finish");
        assert_eq!(
            ledger.read().expect("empty").global(),
            QuotaLimits::new(2, 1)
        );
    });
}
