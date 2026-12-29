//! RAII acquisition and observations shared by the native and queue builds.

use std::{io::Result, marker::PhantomData, time::Duration};

use allocx_bench::{Observation, Output, Workload};
use allocx_lock::{FifoRawMutex, RawMutex};

// The adapter is private: every call site uses a fresh lock, no recursion and
// scoped workers. Neither timeouts nor error paths cancel individual threads.
// The controller can terminate the entire process if a native call wedges.
pub(super) trait Algorithm: Default + Sync {
    const NAME: &'static str;

    fn timeout() -> Duration {
        Duration::from_secs(10)
    }

    unsafe fn enter(&self);

    unsafe fn attempt(&self) -> bool;

    unsafe fn leave(&self);
}

macro_rules! algorithm {
    ($lock:ty, $name:literal) => {
        impl Algorithm for $lock {
            const NAME: &'static str = $name;

            unsafe fn enter(&self) {
                // SAFETY: Scoped, nonrecursive call paired by Held on this thread.
                unsafe { self.lock() }
            }

            unsafe fn attempt(&self) -> bool {
                // SAFETY: Same contract; Held is only created on success.
                unsafe { self.try_lock() }
            }

            unsafe fn leave(&self) {
                // SAFETY: Called once by the acquiring thread while still borrowed.
                unsafe { self.unlock() }
            }
        }
    };
}

algorithm!(RawMutex, "raw");
algorithm!(FifoRawMutex, "fifo");

pub(super) struct Held<'a, L: Algorithm>(&'a L, PhantomData<*mut ()>);

impl<'a, L: Algorithm> Held<'a, L> {
    pub(super) fn lock(lock: &'a L) -> Self {
        // SAFETY: Each scoped task takes one lock at a time. Its guard
        // is always dropped, including on return from a failed check.
        unsafe { lock.enter() };
        Self(lock, PhantomData)
    }

    pub(super) fn attempt(lock: &'a L) -> Option<Self> {
        // SAFETY: The caller has no other guard. Only success creates one.
        unsafe { lock.attempt() }.then(|| Self(lock, PhantomData))
    }
}

impl<L: Algorithm> Drop for Held<'_, L> {
    fn drop(&mut self) {
        // SAFETY: The guard cannot cross threads or be cloned. Its borrow
        // keeps the raw lock alive until the matching unlock has returned.
        unsafe { self.0.leave() }
    }
}

pub(super) struct Evidence;

impl Evidence {
    pub(super) fn observation<'a>(
        key: &'a str,
        index: usize,
        value: u128,
        unit: &'a str,
    ) -> Observation<'a> {
        Observation {
            key,
            index: index as u64,
            value: Some(value),
            unit,
            stage: "completed",
            quality: "exact",
            reason: "",
        }
    }

    pub(super) fn trace(id: &str, setup: &str, seed: u64) -> u64 {
        id.bytes().chain(setup.bytes()).fold(seed, |d, byte| {
            d.rotate_left(7).wrapping_add(u64::from(byte))
        })
    }

    pub(super) fn placement<L: Algorithm>(
        out: &mut Output,
        work: &Workload<'_>,
        cpus: &[usize],
    ) -> Result<()> {
        for (index, &cpu) in cpus.iter().enumerate() {
            out.observation(
                work,
                L::NAME,
                Self::observation("pinned_cpu", index, cpu as u128, "cpu-id"),
            )?;
        }
        Ok(())
    }
}
