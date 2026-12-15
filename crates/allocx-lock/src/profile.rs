//! Sealed static instrumentation. No event ever holds a waiter reference.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Event {
    #[cfg(feature = "diagnostic-events")]
    Lock,
    Contended,
    #[cfg(feature = "diagnostic-events")]
    Try,
    #[cfg(feature = "diagnostic-events")]
    Failed,
    Enqueue,
    Park,
    Wake,
    GateSpin,
    WakeSpin,
}
pub(crate) trait Trace {
    fn tick(&mut self, e: Event);
}
impl Trace for () {
    #[inline(always)]
    fn tick(&mut self, _: Event) {}
}

#[cfg(feature = "diagnostic-events")]
pub(crate) use enabled::{Counters, Delta};
#[cfg(feature = "diagnostic-events")]
pub use enabled::{LockCount, LockSnapshot};
#[cfg(feature = "diagnostic-events")]
mod enabled {
    use super::{Event, Trace};
    use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    /// Per-field independent observation. Dropped diagnostic increments
    /// conservatively make a lower bound, never a wrapped total.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum LockCount {
        /// Exact number observed when that field was read, including at MAX.
        Exact(usize),
        /// At least this many occurrences; a bounded update did not complete.
        LowerBound(usize),
        /// Known overflow beyond the maximum representable count.
        Saturated,
    }
    /// Per-instance lifetime readings. Concurrent producers update the
    /// fields independently; inspect in a quiescent interval to compare them.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct LockSnapshot {
        /// Completed blocking acquisitions, including acquisitions without a wait.
        pub lock_calls: LockCount,
        /// Completed blocking calls that observed contention at least once.
        pub contended_calls: LockCount,
        /// Completed attempts through the nonblocking acquisition API.
        pub try_calls: LockCount,
        /// Subset of nonblocking attempts that did not acquire the lock.
        pub try_failed: LockCount,
        /// Enqueues, including requeue after LIFO barging.
        pub enqueue_events: LockCount,
        /// Calls to the OS wait primitive, including repeated waits after recheck.
        pub park_calls: LockCount,
        /// Calls to the OS wake primitive. Already-notified waiters need not wake.
        pub wake_calls: LockCount,
        /// Spin hints while entering the FIFO queue gate; not time spent spinning.
        pub gate_spin_hints: LockCount,
        /// Spin hints while waiting for the notifier to finish its waiter access.
        pub wake_spin_hints: LockCount,
    }
    /// Only local arithmetic while queued or holding a gate. Event indices
    /// are closed, and the enum cardinality is checked at compile time.
    const N: usize = Event::WakeSpin as usize + 1;
    #[derive(Default)]
    pub(crate) struct Delta {
        value: [usize; N],
        overflow: usize,
    }
    impl Trace for Delta {
        #[inline]
        fn tick(&mut self, e: Event) {
            let i = e as usize;
            let n = &mut self.value[i];
            if *n == usize::MAX {
                self.overflow |= 1 << i;
            } else {
                *n += 1;
            }
        }
    }
    // Static dispatch keeps the algorithm identical in the Loom model,
    // including the sticky flags. This trait is private to the lock.
    pub(crate) trait Word {
        fn load_count(&self) -> usize;
        fn or_bits(&self, mask: usize);
        fn replace(&self, before: usize, after: usize) -> Result<usize, usize>;
    }
    macro_rules! word {
        ($atomic:ty) => {
            impl Word for $atomic {
                #[inline(always)]
                fn load_count(&self) -> usize {
                    self.load(Relaxed)
                }
                #[inline(always)]
                fn or_bits(&self, mask: usize) {
                    self.fetch_or(mask, Relaxed);
                }
                #[inline(always)]
                fn replace(&self, before: usize, after: usize) -> Result<usize, usize> {
                    self.compare_exchange(before, after, Relaxed, Relaxed)
                }
            }
        };
    }
    word!(AtomicUsize);
    #[cfg(all(test, not(miri)))]
    word!(loom::sync::atomic::AtomicUsize);
    pub(crate) struct Counters<T = AtomicUsize> {
        value: [T; N],
        overflow: T,
        dropped: T,
    }
    impl Counters {
        pub(crate) const fn new() -> Self {
            Self {
                value: [const { AtomicUsize::new(0) }; N],
                overflow: AtomicUsize::new(0),
                dropped: AtomicUsize::new(0),
            }
        }
        #[inline]
        pub(crate) fn merge(&self, d: Delta) {
            self.merge_bounded::<4>(d)
        }
    }
    impl<T: Word> Counters<T> {
        #[inline]
        fn merge_bounded<const TRIES: usize>(&self, d: Delta) {
            'event: for (i, inc) in d.value.into_iter().enumerate() {
                if inc == 0 {
                    continue;
                }
                let v = &self.value[i];
                let mut old = v.load_count();
                for _ in 0..TRIES {
                    match v.replace(old, old.saturating_add(inc)) {
                        Ok(_) => {
                            if old.checked_add(inc).is_none() || d.overflow & (1 << i) != 0 {
                                self.overflow.or_bits(1 << i);
                            }
                            continue 'event;
                        }
                        Err(n) => old = n,
                    }
                }
                self.dropped.or_bits(1 << i);
            }
        }
        pub(crate) fn snapshot(&self) -> LockSnapshot {
            let read = |e: Event| {
                let i = e as usize;
                let n = self.value[i].load_count();
                if self.overflow.load_count() & (1 << i) != 0 {
                    LockCount::Saturated
                } else if self.dropped.load_count() & (1 << i) != 0 {
                    LockCount::LowerBound(n)
                } else {
                    LockCount::Exact(n)
                }
            };
            LockSnapshot {
                lock_calls: read(Event::Lock),
                contended_calls: read(Event::Contended),
                try_calls: read(Event::Try),
                try_failed: read(Event::Failed),
                enqueue_events: read(Event::Enqueue),
                park_calls: read(Event::Park),
                wake_calls: read(Event::Wake),
                gate_spin_hints: read(Event::GateSpin),
                wake_spin_hints: read(Event::WakeSpin),
            }
        }
    }
    #[cfg(all(test, not(miri)))]
    #[test]
    fn loom_detail_lost_merge_saturates_only_its_own_field() {
        use loom::{
            sync::{Arc, atomic::AtomicUsize as Model},
            thread,
        };
        loom::model(|| {
            let c = Arc::new(Counters {
                value: core::array::from_fn(|_| Model::new(0)),
                overflow: Model::new(0),
                dropped: Model::new(0),
            });
            let count = |e: Event, n: usize| {
                let mut d = Delta::default();
                d.value[e as usize] = n;
                d
            };
            c.merge_bounded::<4>(count(Event::Enqueue, usize::MAX));
            assert_eq!(c.snapshot().enqueue_events, LockCount::Exact(usize::MAX));
            let other = c.clone();
            let worker = thread::spawn(move || other.merge_bounded::<1>(count(Event::Lock, 1)));
            // One retry budget exercises the same exhaustion branch as four.
            c.merge_bounded::<1>(count(Event::Lock, 1));
            worker.join().expect("join");
            c.merge_bounded::<4>(count(Event::Enqueue, 1));
            c.merge_bounded::<4>(count(Event::Lock, 1));
            let s = c.snapshot();
            assert!(matches!(
                s.lock_calls,
                LockCount::Exact(3) | LockCount::LowerBound(2)
            ));
            assert_eq!(s.enqueue_events, LockCount::Saturated);
            assert_eq!(s.wake_calls, LockCount::Exact(0));
        });
    }
}

#[cfg(feature = "diagnostic-events")]
macro_rules! profiled {
    ($name:ident,$base:ident) => {
        /// Experimental per-instance counters, independent of benchmark
        /// instrumentation. The underlying lock's safety contract applies.
        pub struct $name {
            raw: $base,
            stats: crate::profile::Counters,
        }
        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }
        impl $name {
            /// Creates an unlocked instance with zero observations.
            pub const fn new() -> Self {
                Self {
                    raw: $base::new(),
                    stats: crate::profile::Counters::new(),
                }
            }
            /// Reads independent event counters without acquiring or parking.
            pub fn snapshot(&self) -> crate::LockSnapshot {
                self.stats.snapshot()
            }
            /// Raw unmetered access for observation. Uses the same lock.
            pub fn unmetered(&self) -> &$base {
                &self.raw
            }
            /// # Safety
            /// No recursion, cancellation or forced termination. Pair with
            /// one unlock by the acquiring thread; keep the lock alive.
            pub unsafe fn lock(&self) {
                use crate::profile::{Delta, Event, Trace};
                let mut d = Delta::default();
                // SAFETY: The caller supplies the original lock contract.
                unsafe {
                    self.raw.state.lock_traced(&mut d);
                }
                d.tick(Event::Lock);
                self.stats.merge(d);
            }
            /// # Safety
            /// As for lock; only a successful acquisition requires unlock.
            pub unsafe fn try_lock(&self) -> bool {
                use crate::profile::{Delta, Event, Trace};
                // SAFETY: The caller supplies the original lock contract.
                let success = unsafe { self.raw.try_lock() };
                let mut d = Delta::default();
                d.tick(Event::Try);
                if !success {
                    d.tick(Event::Failed);
                }
                self.stats.merge(d);
                success
            }
            /// # Safety
            /// The caller holds this lock and keeps it alive for the call.
            pub unsafe fn unlock(&self) {
                let mut d = crate::profile::Delta::default();
                // SAFETY: The caller owns the acquisition. After release
                // only this frame's local counters and the lock are read.
                unsafe {
                    self.raw.state.unlock_traced(&mut d);
                }
                self.stats.merge(d);
            }
        }
    };
}
#[cfg(feature = "diagnostic-events")]
pub(crate) use profiled;
