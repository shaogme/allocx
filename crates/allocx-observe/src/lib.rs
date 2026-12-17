//! Single-attempt coherent observations of independent atomic fields.
//!
//! Markers are invalidated by writers, never waited on. This is not a lock:
//! it cannot make non-atomic accesses safe. Every write to the sampled data
//! must occur within a writer guard; all participating atomics use SeqCst.
#![no_std]
#![forbid(unsafe_code)]
#![cfg(target_has_atomic = "ptr")]

use core::sync::atomic::Ordering::SeqCst;

#[cfg(not(all(test, not(miri))))]
use core::sync::atomic::AtomicUsize;

#[cfg(all(test, not(miri)))]
use {core::array, loom::sync::atomic::AtomicUsize};

const ARMED: usize = usize::MAX;
const DISABLED: usize = ARMED - 1;

/// A cache-separated word or record, without relying on a target cache line size.
#[repr(align(128))]
pub struct Padded<T>(T);

/// A shared snapshot was not available; this does not change allocation success.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapshotError {
    /// A writer overlapped the attempt or another reader owns the probe.
    Busy,
    /// A lane exceeded the representable writer count. Exclusive reset is required.
    Disabled,
    /// The ledger cannot establish an exact result.
    Corrupt,
}

/// An inline set of reader-invalidating writer counts.
pub struct Observer<const N: usize> {
    reader: Padded<AtomicUsize>,
    lanes: [Padded<AtomicUsize>; N],
}

/// Keeps a write interval active until dropped, including during unwind.
#[must_use]
pub struct Writer<'a>(&'a AtomicUsize);

struct Probe<'a, const N: usize> {
    owner: &'a Observer<N>,
    marked: usize,
}

impl<T> Padded<T> {
    /// Stores a value at a cache-separated address.
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    /// Borrows the stored value.
    pub const fn get(&self) -> &T {
        &self.0
    }
}

impl<const N: usize> Observer<N> {
    /// Creates an inactive observer.
    #[cfg(not(all(test, not(miri))))]
    pub const fn new() -> Self {
        Self {
            reader: Padded::new(AtomicUsize::new(0)),
            lanes: [const { Padded::new(AtomicUsize::new(0)) }; N],
        }
    }

    #[cfg(all(test, not(miri)))]
    pub fn new() -> Self {
        Self {
            reader: Padded::new(AtomicUsize::new(0)),
            lanes: array::from_fn(|_| Padded::new(AtomicUsize::new(0))),
        }
    }

    /// Enters an interval on an already validated lane. Writers never access
    /// the reader gate and may invalidate an armed lane at any time.
    ///
    /// # Panics
    /// Panics if the caller supplies a lane outside `0..N`.
    pub fn write(&self, index: usize) -> Writer<'_> {
        let word = self.lanes[index].get();
        let mut count = word.load(SeqCst);
        while count != DISABLED {
            let next = if count == ARMED { 1 } else { count + 1 };
            match word.compare_exchange(count, next, SeqCst, SeqCst) {
                Ok(_) => break,
                Err(actual) => count = actual,
            }
        }
        Writer(word)
    }

    /// Calls `sample` at most once. Discard mixed values unless all marks
    /// survive through validation. The callback must not rely on consistency
    /// during sampling or publish anything before successful return.
    pub fn try_read<T>(&self, sample: impl FnOnce() -> T) -> Result<T, SnapshotError> {
        self.reader
            .get()
            .compare_exchange(0, 1, SeqCst, SeqCst)
            .map_err(|_| SnapshotError::Busy)?;
        let mut probe = Probe {
            owner: self,
            marked: 0,
        };
        for lane in &self.lanes {
            lane.get()
                .compare_exchange(0, ARMED, SeqCst, SeqCst)
                .map_err(|state| {
                    if state == DISABLED {
                        SnapshotError::Disabled
                    } else {
                        SnapshotError::Busy
                    }
                })?;
            probe.marked += 1;
        }
        let value = sample();
        probe.validate()?;
        Ok(value)
    }

    /// Restores observation after exclusive access excludes all writers.
    pub fn reset(&mut self) {
        for lane in &self.lanes {
            lane.get().store(0, SeqCst);
        }
        self.reader.get().store(0, SeqCst);
    }
}

impl<const N: usize> Default for Observer<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Writer<'_> {
    fn drop(&mut self) {
        let mut count = self.0.load(SeqCst);
        while count != DISABLED {
            // Only a successful writer increment creates a counted guard. No
            // reader can arm a positive count and disability is irreversible.
            match self.0.compare_exchange(count, count - 1, SeqCst, SeqCst) {
                Ok(_) => break,
                Err(actual) => count = actual,
            }
        }
    }
}

impl<const N: usize> Probe<'_, N> {
    fn validate(&mut self) -> Result<(), SnapshotError> {
        let mut result = Ok(());
        // No other reader may replace our marks. A writer coming and going
        // still leaves zero, not ARMED: there is no version-counter wrap.
        for lane in self.owner.lanes.iter().take(self.marked) {
            if let Err(state) = lane.get().compare_exchange(ARMED, 0, SeqCst, SeqCst) {
                if state == DISABLED {
                    result = Err(SnapshotError::Disabled);
                } else if result.is_ok() {
                    result = Err(SnapshotError::Busy);
                }
            }
        }
        self.marked = 0;
        result
    }
}

impl<const N: usize> Drop for Probe<'_, N> {
    fn drop(&mut self) {
        let _ = self.validate();
        self.owner.reader.get().store(0, SeqCst);
    }
}

#[cfg(all(test, not(miri)))]
#[test]
fn loom_rejects_mixed_pairs_on_a_different_lane() {
    use loom::{model::Builder, sync::Arc, thread};

    let mut model = Builder::new();
    model.preemption_bound = Some(2);
    model.check(|| {
        let observer = Arc::new(Observer::<2>::new());
        let pair = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
        let worker = observer.clone();
        let values = pair.clone();
        let writer = thread::spawn(move || {
            let _write = worker.write(1);
            values[0].store(1, SeqCst);
            values[1].store(1, SeqCst);
        });
        if let Ok((x, y)) = observer.try_read(|| (pair[0].load(SeqCst), pair[1].load(SeqCst))) {
            assert_eq!(x, y);
        }
        writer.join().expect("writer");
        assert_eq!(observer.try_read(|| pair[1].load(SeqCst)), Ok(1));
    });
}

#[cfg(all(test, not(miri)))]
#[test]
fn loom_overlapping_writers_never_arm_while_counted() {
    use loom::{model::Builder, sync::Arc, thread};

    let mut model = Builder::new();
    model.preemption_bound = Some(2);
    model.check(|| {
        let observer = Arc::new(Observer::<1>::new());
        let worker = observer.clone();
        let writer = thread::spawn(move || {
            let _first = worker.write(0);
            assert_eq!(worker.try_read(|| ()), Err(SnapshotError::Busy));
        });
        let second = observer.write(0);
        assert_eq!(observer.try_read(|| ()), Err(SnapshotError::Busy));
        drop(second);
        writer.join().expect("writer");
        assert_eq!(observer.try_read(|| ()), Ok(()));
    });
}

#[cfg(all(test, not(miri)))]
#[test]
fn loom_reader_cannot_rearm_another_reader_or_lose_a_completed_write() {
    use loom::{model::Builder, sync::Arc, thread};

    let mut model = Builder::new();
    model.preemption_bound = Some(2);
    model.check(|| {
        let observer = Arc::new(Observer::<2>::new());
        let worker = observer.clone();
        assert_eq!(
            observer.try_read(|| {
                let other = thread::spawn(move || {
                    assert_eq!(worker.try_read(|| ()), Err(SnapshotError::Busy));
                    drop(worker.write(0));
                });
                other.join().expect("worker");
            }),
            Err(SnapshotError::Busy)
        );
        assert_eq!(observer.try_read(|| ()), Ok(()));
    });
}

#[cfg(all(test, not(miri)))]
#[test]
fn loom_disable_is_sticky_and_partial_marks_are_retired() {
    use loom::model::Builder;

    let mut model = Builder::new();
    model.preemption_bound = Some(2);
    model.check(|| {
        let mut observer = Observer::<2>::new();
        observer.lanes[1].get().store(DISABLED - 1, SeqCst);
        drop(observer.write(1));
        assert_eq!(observer.try_read(|| ()), Err(SnapshotError::Disabled));
        assert_eq!(observer.lanes[0].get().load(SeqCst), 0);
        drop(observer.write(1));
        assert_eq!(observer.try_read(|| ()), Err(SnapshotError::Disabled));
        observer.reset();
        assert_eq!(observer.try_read(|| ()), Ok(()));
    });
}
